use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, post};
use axum::Router;
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::sync::Notify;
use tracing::{error, info, warn};
use turnero::config::{self, ConfigError, Process, Source};
use turnero::turno::{Reglas, Turnero};

const DESCARGA_MAXIMA: Duration = Duration::from_secs(10);
const SONDEO_DESCARGA: Duration = Duration::from_millis(100);
const REVISION: Duration = Duration::from_secs(1);
const ESPERA_AVISADA: Duration = Duration::from_secs(1);
const SALTO: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "host",
];

struct Ajustes {
    direccion: SocketAddr,
    ollama: String,
    reglas: Reglas,
}

impl Ajustes {
    fn leer(source: &(impl Source + ?Sized)) -> Result<Self, ConfigError> {
        let base = Reglas::default();
        let direccion = source
            .get("TURNERO_ADDR")
            .unwrap_or_else(|| "0.0.0.0:8007".into())
            .parse()
            .map_err(|_| ConfigError::Invalid("TURNERO_ADDR"))?;
        let ollama = source
            .get("OLLAMA_URL")
            .unwrap_or_else(|| "http://127.0.0.1:8005".into())
            .trim_end_matches('/')
            .to_string();
        Ok(Self {
            direccion,
            ollama,
            reglas: Reglas {
                gracia: config::seconds(source, "TURNERO_GRACIA_S", base.gracia)?,
                espera_maxima: config::seconds(
                    source,
                    "TURNERO_ESPERA_MAXIMA_S",
                    base.espera_maxima,
                )?,
                duracion_turno: config::seconds(
                    source,
                    "TURNERO_DURACION_TURNO_S",
                    base.duracion_turno,
                )?,
            },
        })
    }
}

struct Compartido {
    turnero: Mutex<Turnero>,
    cambio: Notify,
    ollama: String,
    cliente: reqwest::Client,
    duracion_turno: Duration,
}

type App = Arc<Compartido>;

impl Compartido {
    fn cambiar<T>(&self, accion: impl FnOnce(&mut Turnero) -> T) -> T {
        let resultado = accion(&mut self.turnero.lock().unwrap_or_else(PoisonError::into_inner));
        self.cambio.notify_waiters();
        resultado
    }

    async fn esperar<T>(&self, mut intentar: impl FnMut(&mut Turnero, Instant) -> Option<T>) -> T {
        loop {
            let aviso = self.cambio.notified();
            let mut aviso = std::pin::pin!(aviso);
            aviso.as_mut().enable();
            let logrado = intentar(
                &mut self.turnero.lock().unwrap_or_else(PoisonError::into_inner),
                Instant::now(),
            );
            if let Some(valor) = logrado {
                self.cambio.notify_waiters();
                return valor;
            }
            tokio::select! {
                () = aviso => {}
                () = tokio::time::sleep(REVISION) => {}
            }
        }
    }
}

type Accion = Box<dyn FnOnce(&mut Turnero) + Send>;

struct AlSoltar {
    app: App,
    accion: Option<Accion>,
}

impl AlSoltar {
    fn new(app: &App, accion: impl FnOnce(&mut Turnero) + Send + 'static) -> Self {
        Self {
            app: app.clone(),
            accion: Some(Box::new(accion)),
        }
    }

    fn desarmar(mut self) {
        self.accion = None;
    }
}

impl Drop for AlSoltar {
    fn drop(&mut self) {
        if let Some(accion) = self.accion.take() {
            self.app.cambiar(accion);
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    turnero::init_logging();
    let ajustes = match Ajustes::leer(&Process) {
        Ok(ajustes) => ajustes,
        Err(err) => {
            error!("{err}");
            return ExitCode::FAILURE;
        }
    };
    let cliente = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(cliente) => cliente,
        Err(err) => {
            error!("no pude crear el cliente http: {err}");
            return ExitCode::FAILURE;
        }
    };
    let app: App = Arc::new(Compartido {
        turnero: Mutex::new(Turnero::new(ajustes.reglas)),
        cambio: Notify::new(),
        ollama: ajustes.ollama.clone(),
        cliente,
        duracion_turno: ajustes.reglas.duracion_turno,
    });
    let listener = match tokio::net::TcpListener::bind(ajustes.direccion).await {
        Ok(listener) => listener,
        Err(err) => {
            error!("no pude escuchar en {}: {err}", ajustes.direccion);
            return ExitCode::FAILURE;
        }
    };
    info!(
        direccion = %ajustes.direccion,
        ollama = %ajustes.ollama,
        gracia_s = ajustes.reglas.gracia.as_secs(),
        espera_maxima_s = ajustes.reglas.espera_maxima.as_secs(),
        duracion_turno_s = ajustes.reglas.duracion_turno.as_secs(),
        "turnero escuchando"
    );
    tokio::spawn(vencer_turnos(app.clone()));
    let rutas = Router::new()
        .route("/turno", post(pedir_turno))
        .route("/turno/{id}", delete(devolver_turno))
        .fallback(reenviar)
        .with_state(app);
    if let Err(err) = axum::serve(listener, rutas)
        .with_graceful_shutdown(senal_de_salida())
        .await
    {
        error!("el servidor se cayó: {err}");
        return ExitCode::FAILURE;
    }
    info!("turnero detenido");
    ExitCode::SUCCESS
}

async fn senal_de_salida() {
    let mut terminar =
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(senal) => senal,
            Err(err) => {
                warn!("no puedo escuchar SIGTERM: {err}");
                let _ = tokio::signal::ctrl_c().await;
                return;
            }
        };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminar.recv() => {}
    }
}

async fn vencer_turnos(app: App) {
    let mut reloj = tokio::time::interval(REVISION);
    loop {
        reloj.tick().await;
        let vencido = app
            .turnero
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .vencer(Instant::now());
        if vencido {
            app.cambio.notify_waiters();
            warn!("venció un turno de whisper sin devolver, la gpu vuelve a quedar libre");
        }
    }
}

async fn pedir_turno(State(app): State<App>) -> Response {
    let pedido = Instant::now();
    app.cambiar(|turnero| turnero.pedir_whisper(pedido));
    let retiro = AlSoltar::new(&app, Turnero::retirar_whisper);
    let turno = app
        .esperar(|turnero, ahora| turnero.dar_whisper(ahora))
        .await;
    retiro.desarmar();
    let devolucion = AlSoltar::new(&app, move |turnero| {
        turnero.devolver_whisper(turno);
    });
    info!(
        turno,
        espera_ms = pedido.elapsed().as_millis() as u64,
        "turno dado a whisper"
    );
    match descargar_ollama(&app).await {
        Ok(demora) => {
            devolucion.desarmar();
            info!(
                turno,
                descarga_ms = demora.as_millis() as u64,
                "ollama sin modelos en la gpu"
            );
            let cuerpo = json!({ "turno": turno, "vence_en_s": app.duracion_turno.as_secs() });
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                cuerpo.to_string(),
            )
                .into_response()
        }
        Err(motivo) => {
            drop(devolucion);
            warn!(
                turno,
                "no pude descargar ollama, devuelvo el turno: {motivo}"
            );
            (StatusCode::SERVICE_UNAVAILABLE, motivo).into_response()
        }
    }
}

async fn devolver_turno(State(app): State<App>, Path(turno): Path<u64>) -> StatusCode {
    if app.cambiar(|turnero| turnero.devolver_whisper(turno)) {
        info!(turno, "turno devuelto");
    } else {
        info!(turno, "el turno devuelto ya no estaba vigente");
    }
    StatusCode::NO_CONTENT
}

async fn descargar_ollama(app: &App) -> Result<Duration, String> {
    let inicio = Instant::now();
    for modelo in modelos_cargados(app).await? {
        let respuesta = app
            .cliente
            .post(format!("{}/api/generate", app.ollama))
            .timeout(DESCARGA_MAXIMA)
            .json(&json!({ "model": modelo, "keep_alive": 0 }))
            .send()
            .await
            .map_err(|err| format!("ollama no responde: {err}"))?;
        if !respuesta.status().is_success() {
            return Err(format!(
                "ollama respondió {} al descargar {modelo}",
                respuesta.status()
            ));
        }
    }
    loop {
        if modelos_cargados(app).await?.is_empty() {
            return Ok(inicio.elapsed());
        }
        if inicio.elapsed() >= DESCARGA_MAXIMA {
            return Err(format!(
                "ollama sigue con modelos cargados después de {} s",
                DESCARGA_MAXIMA.as_secs()
            ));
        }
        tokio::time::sleep(SONDEO_DESCARGA).await;
    }
}

async fn modelos_cargados(app: &App) -> Result<Vec<String>, String> {
    let respuesta = app
        .cliente
        .get(format!("{}/api/ps", app.ollama))
        .timeout(DESCARGA_MAXIMA)
        .send()
        .await
        .map_err(|err| format!("ollama no responde: {err}"))?;
    if !respuesta.status().is_success() {
        return Err(format!("ollama respondió {} a /api/ps", respuesta.status()));
    }
    let cuerpo: Value = respuesta
        .json()
        .await
        .map_err(|err| format!("/api/ps no devolvió json: {err}"))?;
    Ok(cuerpo
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|modelo| {
            modelo
                .get("name")
                .or_else(|| modelo.get("model"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect())
}

async fn reenviar(State(app): State<App>, pedido: Request) -> Response {
    let (partes, cuerpo) = pedido.into_parts();
    let salida = if partes.method == Method::POST {
        Some(entrar_chat(&app, partes.uri.path()).await)
    } else {
        None
    };
    let ruta = partes
        .uri
        .path_and_query()
        .map_or("/", |ruta| ruta.as_str());
    let mut reenvio = app
        .cliente
        .request(partes.method.clone(), format!("{}{ruta}", app.ollama))
        .headers(sin_salto(&partes.headers));
    if partes.method != Method::GET && partes.method != Method::HEAD {
        reenvio = reenvio.body(reqwest::Body::wrap_stream(cuerpo.into_data_stream()));
    }
    let respuesta = match reenvio.send().await {
        Ok(respuesta) => respuesta,
        Err(err) => {
            warn!(ruta = %partes.uri.path(), "ollama no responde: {err}");
            return (StatusCode::BAD_GATEWAY, "ollama no responde").into_response();
        }
    };
    let estado = respuesta.status();
    let encabezados = sin_salto(respuesta.headers());
    let flujo = respuesta.bytes_stream().map(move |trozo| {
        let _ = &salida;
        trozo
    });
    let mut vuelta = Response::new(Body::from_stream(flujo));
    *vuelta.status_mut() = estado;
    *vuelta.headers_mut() = encabezados;
    vuelta
}

async fn entrar_chat(app: &App, ruta: &str) -> AlSoltar {
    let llegada = Instant::now();
    app.cambiar(Turnero::esperar_chat);
    let espera = AlSoltar::new(app, Turnero::dejar_de_esperar_chat);
    app.esperar(|turnero, ahora| turnero.entrar_chat(ahora).then_some(()))
        .await;
    espera.desarmar();
    let esperado = llegada.elapsed();
    if esperado > ESPERA_AVISADA {
        info!(
            ruta,
            espera_ms = esperado.as_millis() as u64,
            "el chat esperó la gpu"
        );
    }
    AlSoltar::new(app, |turnero| turnero.salir_chat(Instant::now()))
}

fn sin_salto(encabezados: &HeaderMap) -> HeaderMap {
    let mut limpios = encabezados.clone();
    for nombre in SALTO {
        limpios.remove(nombre);
    }
    limpios
}
