use serde_json::{json, Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PedidoInvalido;

pub fn limitar(cuerpo: &str, tope: u64, modelo: &str) -> Result<String, PedidoInvalido> {
    let mut valor: Value = serde_json::from_str(cuerpo).map_err(|_| PedidoInvalido)?;
    let Some(obj) = valor.as_object_mut() else {
        return Err(PedidoInvalido);
    };
    recortar(obj, "max_tokens", tope);
    if obj.contains_key("max_completion_tokens") {
        recortar(obj, "max_completion_tokens", tope);
    }
    obj.insert("stream".to_string(), json!(true));
    if obj.get("model").and_then(Value::as_str).is_none() {
        obj.insert("model".to_string(), json!(modelo));
    }
    serde_json::to_string(&valor).map_err(|_| PedidoInvalido)
}

fn recortar(obj: &mut Map<String, Value>, clave: &str, tope: u64) {
    let pedido = obj.get(clave).and_then(Value::as_u64).unwrap_or(tope);
    obj.insert(clave.to_string(), json!(pedido.min(tope)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorta_el_pedido_y_obliga_el_stream() {
        let salida = limitar(r#"{"max_tokens": 9000, "messages": []}"#, 2048, "qwen4").unwrap();
        let valor: Value = serde_json::from_str(&salida).unwrap();
        assert_eq!(valor["max_tokens"], json!(2048));
        assert_eq!(valor["stream"], json!(true));
        assert_eq!(valor["model"], json!("qwen4"));
    }

    #[test]
    fn conserva_un_tope_mas_bajo_y_rechaza_lo_que_no_es_json() {
        let salida = limitar(r#"{"max_tokens": 12, "model": "otro"}"#, 2048, "qwen4").unwrap();
        let valor: Value = serde_json::from_str(&salida).unwrap();
        assert_eq!(valor["max_tokens"], json!(12));
        assert_eq!(valor["model"], json!("otro"));
        assert!(limitar("no es json", 10, "qwen4").is_err());
    }
}
