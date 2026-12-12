use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reglas {
    pub gracia: Duration,
    pub espera_maxima: Duration,
    pub duracion_turno: Duration,
}

impl Default for Reglas {
    fn default() -> Self {
        Self {
            gracia: Duration::from_secs(30),
            espera_maxima: Duration::from_secs(10 * 60),
            duracion_turno: Duration::from_secs(90),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gpu {
    Libre,
    Llm { en_curso: u32 },
    Whisper { turno: u64, vence: Instant },
}

#[derive(Debug)]
pub struct Turnero {
    gpu: Gpu,
    chats_esperando: u32,
    whispers_esperando: u32,
    whisper_espera_desde: Option<Instant>,
    ultimo_chat: Option<Instant>,
    proximo_turno: u64,
    reglas: Reglas,
}

impl Turnero {
    pub fn new(reglas: Reglas) -> Self {
        Self {
            gpu: Gpu::Libre,
            chats_esperando: 0,
            whispers_esperando: 0,
            whisper_espera_desde: None,
            ultimo_chat: None,
            proximo_turno: 1,
            reglas,
        }
    }

    pub fn gpu(&self) -> Gpu {
        self.gpu
    }

    pub fn esperar_chat(&mut self) {
        self.chats_esperando += 1;
    }

    pub fn dejar_de_esperar_chat(&mut self) {
        self.chats_esperando = self.chats_esperando.saturating_sub(1);
    }

    pub fn entrar_chat(&mut self, ahora: Instant) -> bool {
        if self.whisper_hambriento(ahora) {
            return false;
        }
        let en_curso = match self.gpu {
            Gpu::Libre => 0,
            Gpu::Llm { en_curso } => en_curso,
            Gpu::Whisper { .. } => return false,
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
}
