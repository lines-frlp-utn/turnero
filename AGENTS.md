# Agentes

Este repo reparte una GPU entre el chat de Ollama y Whisper. Un modelo a la vez. El chat pasa primero.

## Piezas

- `src/turno.rs` es la máquina de estados. No habla por la red y tiene los tests.
- `src/main.rs` escucha en `TURNERO_ADDR` (por defecto `0.0.0.0:8007`), reenvía el chat a `OLLAMA_URL` y entrega turnos en `POST /turno`.
- `POST /local/v1/chat/completions` es el chat del GGUF. Usa `Gpu::Local`, no `Gpu::Llm`. No pide turno de Whisper.
- `src/cupo.rs` recorta los tokens del pedido. `src/vram.rs` lee la salida de `nvidia-smi`.
- llama-server va en `compose.llama.yml`, no en el compose del turnero.

## Verificación

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 scripts/no_comments.py --self-test && python3 scripts/no_comments.py
python3 scripts/conventional_commits.py --self-test
```

## Código

El código va sin comentarios. Eso incluye `//`, `/* */`, `#` y docstrings. Un shebang en la primera línea de un script puede quedar. Los atributos de Rust (`#[tokio::main]`) pueden quedar.

## Commits

Cada commit usa Conventional Commits. El asunto no termina en punto y entra en 100 caracteres.

```text
feat: reparte la gpu entre el chat y whisper
```
