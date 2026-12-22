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

## Chat local

`POST /local/v1/chat/completions` habla con llama-server y devuelve un stream. No usa el turno de Whisper: ese vence a los 90 s. El chat local retiene la GPU hasta que el stream termina, falla o el cliente se desconecta, con un tope de 300 s (`TURNERO_LOCAL_DURACION_S`). Si espera más de 60 s en la cola (`TURNERO_LOCAL_ESPERA_MAXIMA_S`), responde 503.

La prioridad es tics-agent, después Whisper, después este chat. Un chat de Ollama o un turno de Whisper cancelan la generación local, descargan el GGUF y recién entonces entran. Antes de entrar, el chat local descarga los modelos de Ollama. El GGUF puede quedar cargado mientras nadie más pida la GPU. `GET /local/v1/status` dice `libre`, `esperando`, `cargando`, `generando` o `error`.

El cuerpo se recorta a `TURNERO_LOCAL_MAX_TOKENS` (2048) y se fuerza `stream: true`. Esos 300 s hay que mirarlos contra los otros timeouts: tics-agent en producción espera 180 s por llamada, el turno de Whisper dura 90 s y el proxy público de `/qwen4` espera 360 s. El tope local queda adentro del proxy y afuera de los otros dos, así que un chat local no puede comerse el turno de ellos: lo cancelan.

llama-server no se levanta con este compose. Va aparte, solo en localhost, para no reiniciar el turnero:

```bash
docker compose -f compose.llama.yml up -d
```

La imagen es `ghcr.io/ggml-org/llama.cpp:server-cuda` fijada por digest, versión 1.2.0-dev (build 13597). El preset `llama/qwen4.ini` usa el Q2_K de ggml-org (tres partes, 27,9 GB) porque el Q4_K_M pesa 32,9 GB y no entra en los 31 GB de RAM. `--n-cpu-moe 40` deja los expertos de las 40 capas en RAM y el resto en la GPU. Es el valor conservador: todavía no se midió el mínimo que deja unos 500 MB libres con el contexto de 16k lleno. Los flags existen en esta build: `--n-gpu-layers`, `--n-cpu-moe`, `--fit`, `--lazy-mode`, `--ctx-size`, `--parallel`, `--jinja`, `--no-mmproj`. La descarga es `POST /models/unload` con `{"model":"qwen4"}`; el modo router (sin `-m`) es el que publica esa ruta.

Para confirmar que la VRAM se soltó, el contenedor monta `nvidia-smi` y `libnvidia-ml` del host. `nvidia-smi` abre esa biblioteca en caliente y no aparece en `ldd`.
