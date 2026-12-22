pub fn mib_usados(salida: &str) -> Option<u32> {
    let linea = salida
        .lines()
        .map(str::trim)
        .find(|linea| !linea.is_empty())?;
    let numero = linea.split([',', ' ']).find(|parte| !parte.is_empty())?;
    let numero = numero.trim_matches(|c: char| c == '[' || c == ']');
    if numero.eq_ignore_ascii_case("n/a") {
        return None;
    }
    numero.parse().ok()
}

pub fn ociosa(usados: u32, tope: u32) -> bool {
    usados <= tope
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lee_los_mib_de_nvidia_smi() {
        assert_eq!(mib_usados("  214 \n"), Some(214));
        assert_eq!(mib_usados("[N/A]"), None);
        assert_eq!(mib_usados(""), None);
        assert!(ociosa(200, 1024));
        assert!(!ociosa(2048, 1024));
    }
}
