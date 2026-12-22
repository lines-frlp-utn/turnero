use std::net::SocketAddr;
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{Path, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::Router;
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::sync::Notify;
use tracing::{error, info, warn};
use turnero::config::{self, ConfigError, Process, Source};
use turnero::turno::{Fase, PasoLocal, Reglas, Turnero};
use turnero::vram;

const DESCARGA_MAXIMA: Duration = Duration::from_secs(10);
const DESCARGA_LOCAL: Duration = Duration::from_secs(60);
const SONDEO_DESCARGA: Duration = Duration::from_millis(100);
const REVISION: Duration = Duration::from_secs(1);
const ESPERA_AVISADA: Duration = Duration::from_secs(1);
const CUERPO_MAXIMO: usize = 2 * 1024 * 1024;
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
    llama: String,
    modelo: String,
    reglas: Reglas,
    duracion_local: Duration,
    max_tokens: u64,
    vram_ociosa_mib: u32,
    nvidia_smi: String,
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
        let llama = source
            .get("LLAMA_URL")
            .unwrap_or_else(|| "http://127.0.0.1:8096".into())
            .trim_end_matches('/')
            .to_string();
        let modelo = source.get("LLAMA_MODEL").unwrap_or_else(|| "qwen4".into());
        let vram = config::entero(source, "TURNERO_VRAM_OCIOSA_MIB", 1024)?;
        let vram_ociosa_mib =
            u32::try_from(vram).map_err(|_| ConfigError::Invalid("TURNERO_VRAM_OCIOSA_MIB"))?;
        Ok(Self {
            direccion,
            ollama,
            llama,
            modelo,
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
                espera_local: config::seconds(
                    source,
                    "TURNERO_LOCAL_ESPERA_MAXIMA_S",
                    base.espera_local,
                )?,
            },
            duracion_local: config::seconds(
                source,
                "TURNERO_LOCAL_DURACION_S",
                Duration::from_secs(5 * 60),
            )?,
            max_tokens: config::entero(source, "TURNERO_LOCAL_MAX_TOKENS", 2048)?,
            vram_ociosa_mib,
            nvidia_smi: source
                .get("TURNERO_NVIDIA_SMI")
                .unwrap_or_else(|| "nvidia-smi".into()),
        })
    }
}

struct Compartido {
    turnero: Mutex<Turnero>,
    cambio: Notify,
    ollama: String,
    llama: String,
    modelo: String,
    cliente: reqwest::Client,
    duracion_turno: Duration,
    duracion_local: Duration,
    max_tokens: u64,
    vram_ociosa_mib: u32,
    nvidia_smi: String,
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
            let (logrado, novedad) = {
                let turnero = &mut self.turnero.lock().unwrap_or_else(PoisonError::into_inner);
                let logrado = intentar(turnero, Instant::now());
                let novedad = turnero.tomar_novedad();
                (logrado, novedad)
            };
            if novedad {
                self.cambio.notify_waiters();
            }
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

enum PasoGpu {
    Listo(u64),
    Descargar,
}

struct Receptor {
    rx: tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>,
}

impl futures_util::Stream for Receptor {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.get_mut().rx.poll_recv(cx)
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
        llama: ajustes.llama.clone(),
        modelo: ajustes.modelo.clone(),
        cliente,
        duracion_turno: ajustes.reglas.duracion_turno,
        duracion_local: ajustes.duracion_local,
        max_tokens: ajustes.max_tokens,
        vram_ociosa_mib: ajustes.vram_ociosa_mib,
        nvidia_smi: ajustes.nvidia_smi.clone(),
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
        llama = %ajustes.llama,
        modelo = %ajustes.modelo,
        gracia_s = ajustes.reglas.gracia.as_secs(),
        espera_maxima_s = ajustes.reglas.espera_maxima.as_secs(),
        duracion_turno_s = ajustes.reglas.duracion_turno.as_secs(),
        espera_local_s = ajustes.reglas.espera_local.as_secs(),
        duracion_local_s = ajustes.duracion_local.as_secs(),
        max_tokens = ajustes.max_tokens,
        "turnero escuchando"
    );
    tokio::spawn(vencer_turnos(app.clone()));
    let rutas = Router::new()
        .route("/turno", post(pedir_turno))
        .route("/turno/{id}", delete(devolver_turno))
        .route("/local/v1/chat/completions", post(chat_local))
        .route("/local/v1/status", get(estado_local))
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
    let turno = loop {
        let paso = app
            .esperar(|turnero, ahora| {
                if let Some(turno) = turnero.dar_whisper(ahora) {
                    return Some(PasoGpu::Listo(turno));
                }
                if turnero.tomar_descarga_local() {
                    return Some(PasoGpu::Descargar);
                }
                None
            })
            .await;
        match paso {
            PasoGpu::Listo(turno) => break turno,
            PasoGpu::Descargar => {
                if let Err(motivo) = soltar_modelo_local(&app).await {
                    drop(retiro);
                    warn!(
                        "no pude descargar el modelo local, no le doy el turno a whisper: {motivo}"
                    );
                    return (StatusCode::SERVICE_UNAVAILABLE, motivo).into_response();
                }
            }
        }
    };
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

async fn estado_local(State(app): State<App>) -> Response {
    let fase = app
        .turnero
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .fase();
    let nombre = match fase {
        Fase::Libre => "libre",
        Fase::Esperando => "esperando",
        Fase::Cargando => "cargando",
        Fase::Generando => "generando",
        Fase::Error => "error",
    };
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        format!(r#"{{"fase":"{nombre}"}}"#),
    )
        .into_response()
}

async fn chat_local(State(app): State<App>, pedido: Request) -> Response {
    let llegada = Instant::now();
    app.cambiar(|turnero| turnero.esperar_local(llegada));
    let espera = AlSoltar::new(&app, Turnero::dejar_de_esperar_local);
    let paso = app
        .esperar(|turnero, ahora| match turnero.entrar_local(ahora) {
            PasoLocal::Esperar => None,
            otro => Some(otro),
        })
        .await;
    espera.desarmar();
    if paso == PasoLocal::Vencio {
        info!(
            espera_ms = llegada.elapsed().as_millis() as u64,
            "el chat local dejó de esperar"
        );
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "el chat local esperó demasiado",
        )
            .into_response();
    }
    let retener = AlSoltar::new(&app, Turnero::salir_local);
    if paso == PasoLocal::Preparar {
        if let Err(motivo) = preparar_ollama(&app).await {
            app.cambiar(Turnero::marcar_error);
            drop(retener);
            warn!("no pude dejar la gpu lista para el chat local: {motivo}");
            return (StatusCode::SERVICE_UNAVAILABLE, motivo).into_response();
        }
    }
    if cancelado(&app) {
        app.cambiar(Turnero::marcar_error);
        drop(retener);
        return (StatusCode::SERVICE_UNAVAILABLE, "la gpu pasó a otro pedido").into_response();
    }
    app.cambiar(Turnero::modelo_local_listo);
    let mut lectura = std::pin::pin!(axum::body::to_bytes(pedido.into_body(), CUERPO_MAXIMO));
    let bytes = tokio::select! {
        resultado = &mut lectura => {
            match resultado {
                Ok(bytes) => bytes,
                Err(_) => {
                    app.cambiar(Turnero::marcar_error);
                    drop(retener);
                    return (
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "el pedido es demasiado grande",
                    )
                        .into_response();
                }
            }
        }
        _ = avisar_cancel(&app) => {
            app.cambiar(Turnero::marcar_error);
            drop(retener);
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "la gpu pasó a otro pedido",
            )
                .into_response();
        }
    };
    let texto = String::from_utf8_lossy(&bytes);
    let cuerpo = match turnero::cupo::limitar(&texto, app.max_tokens, &app.modelo) {
        Ok(cuerpo) => cuerpo,
        Err(turnero::cupo::PedidoInvalido) => {
            app.cambiar(Turnero::marcar_error);
            drop(retener);
            return (StatusCode::BAD_REQUEST, "el pedido no es un json").into_response();
        }
    };
    info!(
        espera_ms = llegada.elapsed().as_millis() as u64,
        "el chat local tiene la gpu"
    );
    responder_llama(app, retener, cuerpo, llegada)
}

fn responder_llama(app: App, retener: AlSoltar, cuerpo: String, llegada: Instant) -> Response {
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let deadline = tokio::time::Instant::now() + app.duracion_local;
    tokio::spawn(async move {
        let _retener = retener;
        if enviar(&tx, r#"{"fase":"cargando"}"#).await.is_err() {
            return;
        }
        let envio = app
            .cliente
            .post(format!("{}/v1/chat/completions", app.llama))
            .timeout(app.duracion_local)
            .header(header::CONTENT_TYPE, "application/json")
            .body(cuerpo)
            .send();
        tokio::pin!(envio);
        let respuesta = tokio::select! {
            resultado = &mut envio => resultado,
            _ = avisar_cancel(&app) => {
                app.cambiar(Turnero::marcar_error);
                let _ = enviar(&tx, r#"{"fase":"error","detalle":"la gpu pasó a otro pedido"}"#).await;
                return;
            }
            _ = tokio::time::sleep_until(deadline) => {
                app.cambiar(Turnero::marcar_error);
                let _ = enviar(&tx, r#"{"fase":"error","detalle":"se cumplió el tiempo del pedido"}"#).await;
                return;
            }
        };
        let respuesta = match respuesta {
            Ok(respuesta) => respuesta,
            Err(err) => {
                warn!("llama-server no responde: {err}");
                app.cambiar(Turnero::marcar_error);
                let _ = enviar(
                    &tx,
                    r#"{"fase":"error","detalle":"llama-server no responde"}"#,
                )
                .await;
                return;
            }
        };
        if !respuesta.status().is_success() {
            let estado = respuesta.status().as_u16();
            warn!(estado, "llama-server rechazó el chat local");
            app.cambiar(Turnero::marcar_error);
            let _ = enviar(
                &tx,
                &format!(r#"{{"fase":"error","detalle":"llama-server respondió {estado}"}}"#),
            )
            .await;
            return;
        }
        app.cambiar(Turnero::marcar_generando);
        if enviar(&tx, r#"{"fase":"generando"}"#).await.is_err() {
            return;
        }
        let mut flujo = std::pin::pin!(respuesta.bytes_stream());
        loop {
            tokio::select! {
                trozo = flujo.next() => {
                    match trozo {
                        Some(Ok(bytes)) => {
                            if tx.send(Ok(bytes)).await.is_err() {
                                return;
                            }
                        }
                        Some(Err(err)) => {
                            warn!("se cortó llama-server: {err}");
                            app.cambiar(Turnero::marcar_error);
                            let _ = enviar(&tx, r#"{"fase":"error","detalle":"se cortó la respuesta"}"#).await;
                            return;
                        }
                        None => {
                            app.cambiar(Turnero::limpiar_error);
                            info!(
                                total_ms = llegada.elapsed().as_millis() as u64,
                                "el chat local terminó"
                            );
                            return;
                        }
                    }
                }
                _ = avisar_cancel(&app) => {
                    app.cambiar(Turnero::marcar_error);
                    let _ = enviar(&tx, r#"{"fase":"error","detalle":"la gpu pasó a otro pedido"}"#).await;
                    return;
                }
                _ = tokio::time::sleep_until(deadline) => {
                    app.cambiar(Turnero::marcar_error);
                    let _ = enviar(&tx, r#"{"fase":"error","detalle":"se cumplió el tiempo del pedido"}"#).await;
                    return;
                }
            }
        }
    });
    let mut respuesta = Response::new(Body::from_stream(Receptor { rx }));
    *respuesta.status_mut() = StatusCode::OK;
    respuesta.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    respuesta
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    respuesta
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    respuesta
}

async fn enviar(
    tx: &tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>,
    json: &str,
) -> Result<(), ()> {
    tx.send(Ok(Bytes::from(format!("data: {json}\n\n"))))
        .await
        .map_err(|_| ())
}

async fn avisar_cancel(app: &App) {
    loop {
        let aviso = app.cambio.notified();
        let mut aviso = std::pin::pin!(aviso);
        aviso.as_mut().enable();
        if cancelado(app) {
            return;
        }
        aviso.await;
    }
}

fn cancelado(app: &App) -> bool {
    app.turnero
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .local_cancelado()
}

async fn preparar_ollama(app: &App) -> Result<(), String> {
    if cancelado(app) {
        return Err("la gpu pasó a otro pedido".into());
    }
    descargar_ollama(app).await?;
    if cancelado(app) {
        return Err("la gpu pasó a otro pedido".into());
    }
    Ok(())
}

async fn soltar_modelo_local(app: &App) -> Result<(), String> {
    let descarga = descargar_llama(app).await;
    if let Err(motivo) = &descarga {
        if let Ok(usados) = vram_usada(app).await {
            if vram::ociosa(usados, app.vram_ociosa_mib) {
                info!(
                    vram_mib = usados,
                    "llama-server no confirmó la descarga ({motivo}) y la vram ya está libre"
                );
                app.cambiar(Turnero::confirmar_descarga_local);
                return Ok(());
            }
        }
        return Err(motivo.clone());
    }
    confirmar_vram(app).await?;
    app.cambiar(Turnero::confirmar_descarga_local);
    Ok(())
}

async fn descargar_llama(app: &App) -> Result<(), String> {
    let respuesta = app
        .cliente
        .post(format!("{}/models/unload?wait=1", app.llama))
        .timeout(DESCARGA_LOCAL)
        .json(&json!({ "model": app.modelo }))
        .send()
        .await
        .map_err(|err| format!("llama-server no responde: {err}"))?;
    if respuesta.status().is_success() || respuesta.status() == StatusCode::NOT_FOUND {
        return Ok(());
    }
    Err(format!(
        "llama-server respondió {} al descargar",
        respuesta.status()
    ))
}

async fn confirmar_vram(app: &App) -> Result<(), String> {
    let inicio = Instant::now();
    loop {
        let usados = vram_usada(app).await?;
        if vram::ociosa(usados, app.vram_ociosa_mib) {
            info!(vram_mib = usados, "la vram quedó libre");
            return Ok(());
        }
        if inicio.elapsed() >= DESCARGA_LOCAL {
            return Err(format!("la vram sigue en {usados} MiB"));
        }
        tokio::time::sleep(SONDEO_DESCARGA).await;
    }
}

async fn vram_usada(app: &App) -> Result<u32, String> {
    let programa = app.nvidia_smi.clone();
    let salida = tokio::task::spawn_blocking(move || {
        std::process::Command::new(programa)
            .args(["--query-gpu=memory.used", "--format=csv,noheader,nounits"])
            .output()
    })
    .await
    .map_err(|err| format!("no pude mirar la vram: {err}"))?
    .map_err(|err| format!("nvidia-smi no corrió: {err}"))?;
    if !salida.status.success() {
        let detalle = String::from_utf8_lossy(&salida.stderr);
        return Err(format!("nvidia-smi falló: {detalle}"));
    }
    let texto = String::from_utf8_lossy(&salida.stdout);
    vram::mib_usados(&texto).ok_or_else(|| format!("nvidia-smi no dio un número: {texto}"))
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
        match entrar_chat(&app, partes.uri.path()).await {
            Ok(guardia) => Some(guardia),
            Err(respuesta) => return respuesta,
        }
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

async fn entrar_chat(app: &App, ruta: &str) -> Result<AlSoltar, Response> {
    let llegada = Instant::now();
    app.cambiar(Turnero::esperar_chat);
    let espera = AlSoltar::new(app, Turnero::dejar_de_esperar_chat);
    loop {
        let paso = app
            .esperar(|turnero, ahora| {
                if turnero.entrar_chat(ahora) {
                    return Some(PasoGpu::Listo(0));
                }
                if turnero.tomar_descarga_local() {
                    return Some(PasoGpu::Descargar);
                }
                None
            })
            .await;
        match paso {
            PasoGpu::Descargar => {
                if let Err(motivo) = soltar_modelo_local(app).await {
                    drop(espera);
                    warn!(ruta, "no pude descargar el modelo local: {motivo}");
                    return Err((StatusCode::SERVICE_UNAVAILABLE, motivo).into_response());
                }
            }
            PasoGpu::Listo(_) => break,
        }
    }
    espera.desarmar();
    let esperado = llegada.elapsed();
    if esperado > ESPERA_AVISADA {
        info!(
            ruta,
            espera_ms = esperado.as_millis() as u64,
            "el chat esperó la gpu"
        );
    }
    Ok(AlSoltar::new(app, |turnero| {
        turnero.salir_chat(Instant::now())
    }))
}

fn sin_salto(encabezados: &HeaderMap) -> HeaderMap {
    let mut limpios = encabezados.clone();
    for nombre in SALTO {
        limpios.remove(nombre);
    }
    limpios
}
