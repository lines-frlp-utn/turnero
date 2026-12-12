# Turnero

Reparte una GPU de 8 GB entre el chat de Ollama y Whisper. Entra un solo modelo por vez. El chat pasa primero.

Escucha en `0.0.0.0:8007`. tics-agent apunta `CHAT_BASE_URL` a `http://<host>:8007/v1`. El turnero reenvía cada pedido a Ollama, con streaming. Antes de darle la GPU a Whisper, descarga el modelo de Ollama.

`transcribe` pide `POST /turno` y devuelve `DELETE /turno/{id}`. El turno llega cuando no hay chats en curso ni esperando y pasaron 30 segundos del último. Si Whisper lleva 10 minutos esperando, los chats nuevos esperan a que terminen los que están en curso y entra el tramo. Un turno que no se devuelve vence a los 90 segundos.

```bash
cargo build --release
OLLAMA_URL=http://127.0.0.1:8005 ./target/release/turnero
```

En la máquina con GPU, al lado de Ollama:

```bash
docker compose up -d --build
```

Las variables están en [`.env.example`](.env.example).
