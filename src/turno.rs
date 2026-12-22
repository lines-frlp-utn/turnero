use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reglas {
    pub gracia: Duration,
    pub espera_maxima: Duration,
    pub duracion_turno: Duration,
    pub espera_local: Duration,
}

impl Default for Reglas {
    fn default() -> Self {
        Self {
            gracia: Duration::from_secs(30),
            espera_maxima: Duration::from_secs(10 * 60),
            duracion_turno: Duration::from_secs(90),
            espera_local: Duration::from_secs(60),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gpu {
    Libre,
    Llm { en_curso: u32 },
    Whisper { turno: u64, vence: Instant },
    Local,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasoLocal {
    Esperar,
    Vencio,
    Preparar,
    Listo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fase {
    Libre,
    Esperando,
    Cargando,
    Generando,
    Error,
}

#[derive(Debug)]
pub struct Turnero {
    gpu: Gpu,
    chats_esperando: u32,
    whispers_esperando: u32,
    locales_esperando: u32,
    whisper_espera_desde: Option<Instant>,
    local_desde: Option<Instant>,
    ultimo_chat: Option<Instant>,
    proximo_turno: u64,
    reglas: Reglas,
    modelo_local: bool,
    descarga_local: bool,
    local_cancelado: bool,
    generando: bool,
    error_local: bool,
    novedad: bool,
}

impl Turnero {
    pub fn new(reglas: Reglas) -> Self {
        Self {
            gpu: Gpu::Libre,
            chats_esperando: 0,
            whispers_esperando: 0,
            locales_esperando: 0,
            whisper_espera_desde: None,
            local_desde: None,
            ultimo_chat: None,
            proximo_turno: 1,
            reglas,
            modelo_local: false,
            descarga_local: false,
            local_cancelado: false,
            generando: false,
            error_local: false,
            novedad: false,
        }
    }

    pub fn gpu(&self) -> Gpu {
        self.gpu
    }

    pub fn modelo_local(&self) -> bool {
        self.modelo_local
    }

    pub fn local_cancelado(&self) -> bool {
        self.local_cancelado
    }

    pub fn fase(&self) -> Fase {
        if self.gpu == Gpu::Local {
            if self.generando {
                Fase::Generando
            } else {
                Fase::Cargando
            }
        } else if self.locales_esperando > 0 {
            Fase::Esperando
        } else if self.error_local {
            Fase::Error
        } else {
            Fase::Libre
        }
    }

    pub fn tomar_novedad(&mut self) -> bool {
        let novedad = self.novedad;
        self.novedad = false;
        novedad
    }

    pub fn tomar_descarga_local(&mut self) -> bool {
        let pedido = self.descarga_local;
        self.descarga_local = false;
        pedido
    }

    pub fn esperar_chat(&mut self) {
        self.chats_esperando += 1;
    }

    pub fn dejar_de_esperar_chat(&mut self) {
        self.chats_esperando = self.chats_esperando.saturating_sub(1);
    }

    pub fn entrar_chat(&mut self, ahora: Instant) -> bool {
        if self.gpu == Gpu::Local {
            self.local_cancelado = true;
            self.novedad = true;
            return false;
        }
        if self.modelo_local {
            self.descarga_local = true;
            self.novedad = true;
            return false;
        }
        if self.whisper_hambriento(ahora) {
            return false;
        }
        let en_curso = match self.gpu {
            Gpu::Libre => 0,
            Gpu::Llm { en_curso } => en_curso,
            Gpu::Whisper { .. } | Gpu::Local => return false,
        };
        self.gpu = Gpu::Llm {
            en_curso: en_curso + 1,
        };
        self.dejar_de_esperar_chat();
        true
    }

    pub fn salir_chat(&mut self, ahora: Instant) {
        if let Gpu::Llm { en_curso } = self.gpu {
            self.ultimo_chat = Some(ahora);
            self.gpu = match en_curso.saturating_sub(1) {
                0 => Gpu::Libre,
                en_curso => Gpu::Llm { en_curso },
            };
        }
    }

    pub fn pedir_whisper(&mut self, ahora: Instant) {
        self.whispers_esperando += 1;
        self.whisper_espera_desde.get_or_insert(ahora);
    }

    pub fn retirar_whisper(&mut self) {
        self.whispers_esperando = self.whispers_esperando.saturating_sub(1);
        if self.whispers_esperando == 0 {
            self.whisper_espera_desde = None;
        }
    }

    pub fn dar_whisper(&mut self, ahora: Instant) -> Option<u64> {
        if self.gpu == Gpu::Local {
            self.local_cancelado = true;
            self.novedad = true;
            return None;
        }
        if self.modelo_local {
            self.descarga_local = true;
            self.novedad = true;
            return None;
        }
        if self.gpu != Gpu::Libre {
            return None;
        }
        let chat_reciente = self
            .ultimo_chat
            .is_some_and(|fin| ahora.saturating_duration_since(fin) < self.reglas.gracia);
        let tranquilo = self.chats_esperando == 0 && !chat_reciente;
        if !tranquilo && !self.whisper_hambriento(ahora) {
            return None;
        }
        let turno = self.proximo_turno;
        self.proximo_turno += 1;
        self.gpu = Gpu::Whisper {
            turno,
            vence: ahora + self.reglas.duracion_turno,
        };
        self.whispers_esperando = self.whispers_esperando.saturating_sub(1);
        self.whisper_espera_desde = (self.whispers_esperando > 0).then_some(ahora);
        Some(turno)
    }

    pub fn devolver_whisper(&mut self, turno: u64) -> bool {
        match self.gpu {
            Gpu::Whisper { turno: actual, .. } if actual == turno => {
                self.gpu = Gpu::Libre;
                true
            }
            _ => false,
        }
    }

    pub fn vencer(&mut self, ahora: Instant) -> bool {
        match self.gpu {
            Gpu::Whisper { vence, .. } if ahora >= vence => {
                self.gpu = Gpu::Libre;
                true
            }
            _ => false,
        }
    }

    pub fn esperar_local(&mut self, ahora: Instant) {
        self.locales_esperando += 1;
        self.local_desde.get_or_insert(ahora);
        self.error_local = false;
    }

    pub fn dejar_de_esperar_local(&mut self) {
        self.locales_esperando = self.locales_esperando.saturating_sub(1);
        if self.locales_esperando == 0 {
            self.local_desde = None;
        }
    }

    pub fn entrar_local(&mut self, ahora: Instant) -> PasoLocal {
        if self.locales_esperando == 0 {
            return PasoLocal::Esperar;
        }
        if self.local_vencio(ahora) {
            self.dejar_un_local(ahora);
            return PasoLocal::Vencio;
        }
        if !self.puede_local() {
            return PasoLocal::Esperar;
        }
        self.dejar_un_local(ahora);
        self.gpu = Gpu::Local;
        self.local_cancelado = false;
        self.generando = false;
        if self.modelo_local {
            PasoLocal::Listo
        } else {
            PasoLocal::Preparar
        }
    }

    pub fn salir_local(&mut self) {
        if self.gpu == Gpu::Local {
            self.gpu = Gpu::Libre;
            self.generando = false;
            self.novedad = true;
        }
        self.local_cancelado = false;
    }

    pub fn modelo_local_listo(&mut self) {
        if self.gpu == Gpu::Local {
            self.modelo_local = true;
        }
    }

    pub fn marcar_generando(&mut self) {
        if self.gpu == Gpu::Local {
            self.generando = true;
        }
    }

    pub fn marcar_error(&mut self) {
        self.error_local = true;
    }

    pub fn limpiar_error(&mut self) {
        self.error_local = false;
    }

    pub fn confirmar_descarga_local(&mut self) {
        self.modelo_local = false;
        self.descarga_local = false;
        self.novedad = true;
    }

    pub fn fallo_descarga_local(&mut self) {
        self.descarga_local = false;
        self.novedad = true;
    }

    fn dejar_un_local(&mut self, ahora: Instant) {
        self.locales_esperando = self.locales_esperando.saturating_sub(1);
        self.local_desde = (self.locales_esperando > 0).then_some(ahora);
    }

    fn puede_local(&self) -> bool {
        self.gpu == Gpu::Libre && self.chats_esperando == 0 && self.whispers_esperando == 0
    }

    fn local_vencio(&self, ahora: Instant) -> bool {
        self.local_desde
            .is_some_and(|desde| ahora.saturating_duration_since(desde) >= self.reglas.espera_local)
    }

    fn whisper_hambriento(&self, ahora: Instant) -> bool {
        self.whisper_espera_desde.is_some_and(|desde| {
            ahora.saturating_duration_since(desde) >= self.reglas.espera_maxima
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    fn turnero() -> (Turnero, Instant) {
        (Turnero::new(Reglas::default()), Instant::now())
    }

    fn chat(turnero: &mut Turnero, ahora: Instant) -> bool {
        turnero.esperar_chat();
        let entro = turnero.entrar_chat(ahora);
        if !entro {
            turnero.dejar_de_esperar_chat();
        }
        entro
    }

    fn preparar_local(turnero: &mut Turnero, ahora: Instant) -> PasoLocal {
        turnero.esperar_local(ahora);
        let paso = turnero.entrar_local(ahora);
        if paso == PasoLocal::Preparar {
            turnero.modelo_local_listo();
        }
        paso
    }

    #[test]
    fn un_chat_pasa_con_la_gpu_libre_y_se_suman_los_que_llegan() {
        let (mut t, t0) = turnero();
        assert!(chat(&mut t, t0));
        assert!(chat(&mut t, t0));
        assert_eq!(t.gpu(), Gpu::Llm { en_curso: 2 });
        t.salir_chat(t0);
        t.salir_chat(t0);
        assert_eq!(t.gpu(), Gpu::Libre);
    }

    #[test]
    fn un_chat_espera_mientras_whisper_tiene_la_gpu() {
        let (mut t, t0) = turnero();
        t.pedir_whisper(t0);
        let turno = t.dar_whisper(t0).unwrap();
        assert!(!chat(&mut t, t0 + S));
        assert!(t.devolver_whisper(turno));
        assert!(chat(&mut t, t0 + 2 * S));
    }

    #[test]
    fn whisper_espera_la_gracia_despues_de_un_chat() {
        let (mut t, t0) = turnero();
        assert!(chat(&mut t, t0));
        t.salir_chat(t0 + S);
        t.pedir_whisper(t0 + S);
        assert_eq!(t.dar_whisper(t0 + 30 * S), None);
        assert!(t.dar_whisper(t0 + 31 * S).is_some());
    }

    #[test]
    fn whisper_no_entra_con_la_gpu_ocupada_por_un_chat() {
        let (mut t, t0) = turnero();
        assert!(chat(&mut t, t0));
        t.pedir_whisper(t0);
        assert_eq!(t.dar_whisper(t0 + 60 * S), None);
    }

    #[test]
    fn whisper_no_entra_mientras_un_chat_espera() {
        let (mut t, t0) = turnero();
        t.esperar_chat();
        t.pedir_whisper(t0);
        assert_eq!(t.dar_whisper(t0 + 60 * S), None);
        t.dejar_de_esperar_chat();
        assert!(t.dar_whisper(t0 + 60 * S).is_some());
    }

    #[test]
    fn whisper_hambriento_frena_chats_nuevos_y_entra_al_vaciarse() {
        let (mut t, t0) = turnero();
        assert!(chat(&mut t, t0));
        t.pedir_whisper(t0);
        let hambre = t0 + 10 * 60 * S;
        assert!(chat(&mut t, hambre - S));
        assert!(!chat(&mut t, hambre));
        t.esperar_chat();
        t.salir_chat(hambre);
        assert_eq!(t.dar_whisper(hambre), None);
        t.salir_chat(hambre);
        assert!(t.dar_whisper(hambre).is_some());
        assert!(!t.entrar_chat(hambre));
    }

    #[test]
    fn un_pedido_retirado_no_deja_chats_frenados() {
        let (mut t, t0) = turnero();
        t.pedir_whisper(t0);
        t.retirar_whisper();
        assert!(chat(&mut t, t0 + 20 * 60 * S));
    }

    #[test]
    fn el_segundo_pedido_conserva_su_propia_espera() {
        let (mut t, t0) = turnero();
        t.pedir_whisper(t0);
        t.pedir_whisper(t0);
        let turno = t.dar_whisper(t0).unwrap();
        t.devolver_whisper(turno);
        assert!(chat(&mut t, t0 + S));
        assert!(!chat(&mut t, t0 + 10 * 60 * S));
    }

    #[test]
    fn devolver_un_turno_viejo_no_libera_la_gpu() {
        let (mut t, t0) = turnero();
        t.pedir_whisper(t0);
        let viejo = t.dar_whisper(t0).unwrap();
        assert!(t.vencer(t0 + 90 * S));
        t.pedir_whisper(t0 + 90 * S);
        let nuevo = t.dar_whisper(t0 + 90 * S).unwrap();
        assert_ne!(viejo, nuevo);
        assert!(!t.devolver_whisper(viejo));
        assert!(!chat(&mut t, t0 + 91 * S));
        assert!(t.devolver_whisper(nuevo));
        assert!(chat(&mut t, t0 + 91 * S));
    }

    #[test]
    fn un_turno_vencido_libera_la_gpu() {
        let (mut t, t0) = turnero();
        t.pedir_whisper(t0);
        t.dar_whisper(t0).unwrap();
        assert!(!t.vencer(t0 + 89 * S));
        assert!(!chat(&mut t, t0 + 89 * S));
        assert!(t.vencer(t0 + 90 * S));
        assert!(chat(&mut t, t0 + 90 * S));
    }

    #[test]
    fn el_local_no_comparte_la_gpu_con_un_chat_ni_con_whisper() {
        let (mut t, t0) = turnero();
        assert_eq!(preparar_local(&mut t, t0), PasoLocal::Preparar);
        assert_eq!(t.gpu(), Gpu::Local);
        assert!(!chat(&mut t, t0));
        t.pedir_whisper(t0);
        assert_eq!(t.dar_whisper(t0), None);
        t.retirar_whisper();
        t.esperar_local(t0);
        assert_eq!(t.entrar_local(t0), PasoLocal::Esperar);
        assert_eq!(t.gpu(), Gpu::Local);
    }

    #[test]
    fn el_local_no_entra_si_hay_un_chat_o_whisper_esperando() {
        let (mut t, t0) = turnero();
        t.esperar_chat();
        t.esperar_local(t0);
        assert_eq!(t.entrar_local(t0), PasoLocal::Esperar);
        t.dejar_de_esperar_chat();
        t.dejar_de_esperar_local();
        t.pedir_whisper(t0);
        t.esperar_local(t0);
        assert_eq!(t.entrar_local(t0), PasoLocal::Esperar);
        assert_eq!(t.fase(), Fase::Esperando);
    }

    #[test]
    fn el_local_que_espera_demasiado_se_rinde() {
        let (mut t, t0) = turnero();
        assert!(chat(&mut t, t0));
        t.esperar_local(t0);
        assert_eq!(t.entrar_local(t0 + 59 * S), PasoLocal::Esperar);
        assert_eq!(t.entrar_local(t0 + 60 * S), PasoLocal::Vencio);
        assert_eq!(t.gpu(), Gpu::Llm { en_curso: 1 });
        assert_eq!(t.fase(), Fase::Libre);
    }

    #[test]
    fn un_chat_cancela_al_local_y_entra_cuando_suelta() {
        let (mut t, t0) = turnero();
        assert_eq!(preparar_local(&mut t, t0), PasoLocal::Preparar);
        assert!(t.modelo_local());
        assert!(!chat(&mut t, t0));
        assert!(t.local_cancelado());
        assert!(t.tomar_novedad());
        t.salir_local();
        assert!(!chat(&mut t, t0));
        assert!(t.tomar_descarga_local());
        t.fallo_descarga_local();
        assert!(!chat(&mut t, t0));
        assert_eq!(t.gpu(), Gpu::Libre);
        assert!(t.modelo_local());
        t.confirmar_descarga_local();
        assert!(chat(&mut t, t0));
        assert_eq!(t.gpu(), Gpu::Llm { en_curso: 1 });
    }

    #[test]
    fn whisper_tambien_cancela_al_local() {
        let (mut t, t0) = turnero();
        assert_eq!(preparar_local(&mut t, t0), PasoLocal::Preparar);
        t.pedir_whisper(t0);
        assert_eq!(t.dar_whisper(t0), None);
        assert!(t.local_cancelado());
        t.salir_local();
        assert_eq!(t.dar_whisper(t0), None);
        assert!(t.tomar_descarga_local());
        t.confirmar_descarga_local();
        assert!(t.dar_whisper(t0).is_some());
        assert_eq!(
            t.gpu(),
            Gpu::Whisper {
                turno: 1,
                vence: t0 + 90 * S
            }
        );
    }

    #[test]
    fn una_descarga_fallida_no_le_entrega_la_gpu_a_nadie() {
        let (mut t, t0) = turnero();
        assert_eq!(preparar_local(&mut t, t0), PasoLocal::Preparar);
        t.salir_local();
        t.esperar_chat();
        assert!(!t.entrar_chat(t0));
        t.fallo_descarga_local();
        assert!(!t.entrar_chat(t0 + S));
        assert_ne!(t.gpu(), Gpu::Llm { en_curso: 1 });
        t.dejar_de_esperar_chat();
        t.pedir_whisper(t0);
        assert_eq!(t.dar_whisper(t0), None);
        t.fallo_descarga_local();
        assert_eq!(t.dar_whisper(t0), None);
        assert!(t.modelo_local());
        assert_eq!(t.gpu(), Gpu::Libre);
    }

    #[test]
    fn el_modelo_local_queda_cargado_al_soltar_la_gpu() {
        let (mut t, t0) = turnero();
        assert_eq!(preparar_local(&mut t, t0), PasoLocal::Preparar);
        t.marcar_generando();
        assert_eq!(t.fase(), Fase::Generando);
        t.limpiar_error();
        t.salir_local();
        assert_eq!(t.gpu(), Gpu::Libre);
        assert!(t.modelo_local());
        t.esperar_local(t0);
        assert_eq!(t.entrar_local(t0), PasoLocal::Listo);
        assert_eq!(t.fase(), Fase::Cargando);
    }
}
