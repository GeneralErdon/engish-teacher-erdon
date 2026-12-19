# Configuration reference

All settings live in `.env` (start from [`.env.example`](../.env.example)). Docker Compose passes the file to `api` and `pron`; `just` loads it too.

Variables use the `VT_` prefix and are validated at startup by the api's settings (`services/api/src/config.rs`), before it binds: a wrong type, an out-of-range number or an unknown enum value stops the service with a clear message. An empty value (`VT_X=`) means "use the default".

## api (`services/api/src/config.rs`)

| Variable | Type | Default | Description |
|---|---|---|---|
| `VT_PROFILE` | `cpu \| nvidia \| amd \| external` | `cpu` | Docker Compose profile used by `just up` / `just dev`; selects defaults shown in the UI |
| `VT_HOST` / `VT_PORT` | str / int | `127.0.0.1` / `8080` | Bind address of `vt-api`. The Docker image sets `0.0.0.0:8080` and compose publishes it on `127.0.0.1:8080`; change the `ports:` mapping in `compose.yaml` rather than these |
| `VT_CORS_ORIGINS` | JSON list of origins | desktop app + Vite dev server | Origins allowed to call the api cross-origin: `tauri://localhost` (Linux/macOS app), `http://tauri.localhost` (Windows app), `http://localhost:1420` (dev, for tools that call the api directly: the dev UI goes through Vite's proxy). The browser UI is same-origin and needs nothing |
| `VT_UI_DIR` | existing directory | unset | Built UI to serve at `/` (browser / home-lab mode). The Docker image sets `/app/ui` |
| `VT_LOG_LEVEL` | `DEBUG \| INFO \| WARNING \| ERROR \| CRITICAL` | `INFO` | Logging level |
| `VT_LLM_PROVIDER` | `ollama \| ollama_cloud \| openai \| anthropic \| gemini \| openai_compatible \| anthropic_compatible` | `openai_compatible` | How to talk to `VT_LLM_BASE_URL` ([chat model providers](#chat-model-providers)) |
| `VT_LLM_BASE_URL` | URL | `http://llm:8080/v1` | Chat endpoint. Only applies until a provider is saved from the UI |
| `VT_LLM_MODEL` | str | `gemma-3-4b-it-q4` | Model id as the endpoint expects it (matches the `cpu` profile; `gemma-3-12b-it-q4` for a 12–16 GB GPU) |
| `VT_LLM_API_KEY` | secret | empty | Providers that need a key |
| `VT_LLM_TEMPERATURE` | float 0–2 | `0.6` | Teacher creativity |
| `VT_STT_BACKEND` | `openai \| whispercpp` | `openai` | Default speech recognition engine until one is saved in Settings → Voice: `openai` is Speaches (CPU), `whispercpp` is whisper.cpp on the GPU ([GPU speech recognition](#gpu-speech-recognition-whispercpp)) |
| `VT_STT_BASE_URL` | URL | `http://stt:8000/v1` | STT endpoint |
| `VT_STT_MODEL` | str | `Systran/faster-distil-whisper-small.en` | Default speech-recognition model until you save one in Settings → Voice. Speaches model id, downloaded on Speaches' first start ([voice setup](#voice-setup)); on a GPU, `Systran/faster-whisper-large-v3-turbo` |
| `VT_STT_GPU_BASE_URL` | URL | `http://stt-gpu:8080/v1` | The whisper.cpp server (`just dev-api` sets `http://localhost:8002/v1`) |
| `VT_STT_GPU_MODELS_ROOT` | path | `/models` | Where the whisper.cpp server sees the models folder (`VT_SPEECH_MODELS_DIR`); the api tells it to load files from there |
| `VT_STT_GPU_MODEL` | `org/name/file` | `ggerganov/whisper.cpp/ggml-small.en-q8_0.bin` | GGML model whisper.cpp starts with; `just voice gpu` downloads it. Also the one it falls back to after a failed load |
| `VT_TTS_BASE_URL` | URL | `http://tts:8000/v1` | TTS endpoint: the same Speaches as STT. Any server with an OpenAI-compatible `/audio/speech` that streams raw PCM at 24 kHz works, e.g. Kokoro-FastAPI on port `8880` |
| `VT_TTS_MODEL` | str | `speaches-ai/Kokoro-82M-v1.0-ONNX` | Default voice model until you save one in Settings → Voice. Kokoro on ONNX Runtime, downloaded once ([voice setup](#voice-setup)). Lighter (~120 MB): `speaches-ai/Kokoro-82M-v1.0-ONNX-int8`. Kokoro-FastAPI: `kokoro` |
| `VT_TTS_VOICE` | str | `af_heart` | Default voice until you save one in Settings → Voice. Tutor voice: American (`af_*`, `am_*`) or British (`bf_*`, `bm_*`) English, e.g. `am_michael`, `bf_emma` |
| `VT_TTS_SPEED` | float 0.7–1.3 | `0.95` | Default speaking speed until you save one in Settings → Voice. Slightly slower helps learners |
| `VT_MAX_TURN_S` | int 30–300 | `120` | Longest spoken turn, in seconds. Settings → Voice offers 30 s, 1, 2, 3 and 5 min |
| `VT_SPEECH_MODELS_DIR` | directory (the api creates it) | unset | The Hugging Face cache folder shared with Speaches. Set, Settings → Voice downloads and removes models there; unset, the model lists are read-only. Docker Compose sets `/data/models`; on Linux `just dev-api` sets `data/models` (not on Windows or macOS, where the Speaches container would not share file ownership with your user). On Linux the Speaches container writes there as uid 1000, so the folder must be writable by that user (it is when a uid-1000 user cloned the repository) |
| `VT_PRON_BASE_URL` | URL | `http://pron:8001` | Pronunciation service |
| `VT_LEARNER_L1` | ISO 639 code | `es` | Learner's native language (explanations and typical errors) |
| `VT_LEARNER_LEVEL` | `A1…C2` | `B1` | Starting level. Changeable in the app (**Settings → Learning**), which wins |
| `VT_LEARNER_EXPLANATIONS` | `english \| native` | `native` | Language of correction explanations: English, or `VT_LEARNER_L1`. Changeable in the app |
| `VT_NOTES_DIR` | path | `/data/notes` | The learning folder: each conversation's note, `progress.md`, exercises and guides, in plain Markdown (not encrypted). **Settings → Learning** can save another folder; this one stays the default and the fallback when the saved one cannot be written. `~` is the api user's home; `just dev-api` sets `data/notes` |
| `TZ` | time zone | `UTC` (Docker) | The api's local time: the learning folder's note names and dates. Docker Compose passes it to the api (`TZ=Europe/Madrid` in `.env`) |
| `VT_DATABASE_URL` | `sqlite:///` URL | `sqlite:////data/voice-tutor.db` | Settings saved from the UI (providers, API keys, learner profile), the keys [sealed](#encryption). Four slashes for an absolute path, three for a relative one. Only SQLite for now |
| `VT_SECRET_KEY` | base64, 32 bytes | *(unset)* | Master key of the saved API keys. Unset: the key file, else the OS keyring, else a new key file ([encryption](#encryption)) |
| `VT_SECRET_KEY_FILE` | path | `/data/secret.key` | Where the key lives when there is no keyring (Docker), mode `0600` |
| `VT_KEYRING` | bool | `true` | Keep the key in the OS keyring when there is one |
| `VT_KEEP_AUDIO` | bool | `false` | Keep raw audio for debugging |
| `VT_LOCAL_ENGINES_DIR` | existing directory | unset | Turns on **local mode**, the all-in-one app's wiring: the folder holding the pinned engines, `llama/llama-server` and `whisper/whisper-server` (`.exe` on Windows). Set, the api starts and watches the engines itself, answers only to its loopback names, and needs `VT_SPEECH_MODELS_DIR`. Unset, the Docker wiring, unchanged ([local mode](#local-mode-the-all-in-one-app)) |
| `VT_LOG_DIR` | directory (the api creates it) | unset | Where the api writes `api.log` (rotated at 5 MiB, three old files kept), besides its console output. In local mode the engines' logs (`router.log`, `recognition.log`) go there too, or to `logs/` beside the models folder when it is unset. Unset: console only |
| `VT_API_TOKEN` | text | unset | A token every request must carry: `Authorization: Bearer <token>` on HTTP, `?token=<token>` on the conversation's WebSocket; without it the answer is `401`. The phone app sets a new one at each launch, since other apps on the phone can reach its loopback port. A CORS preflight needs none, and may then ask for `Authorization`. Never logged. Unset: no token (Docker, desktop) |

`just dev-api` runs the api on your machine, so it overrides the model URLs with the ports Compose publishes on `127.0.0.1` (stt and tts `8000`, llm `8081`, pron `8001`) and stores data in `./data` (`data/voice-tutor.db`, `data/secret.key` when there is no keyring).

### The learning folder from the app

**Settings → Learning** saves another folder than `VT_NOTES_DIR`, and **Browse…** picks it from the folders of the computer that runs the api: the api lists them (`GET /v1/notebook/folders`), so the browser works the same from the desktop app, a browser, a phone or Docker, and shows the folders the api itself sees (hidden ones left out). Saving checks the folder can be written. Inside Docker those are the container's folders: mount your notes (for example your Obsidian vault) and choose the mounted path.

The browser shows **folder names only** (never files or their contents) for any folder the api's user can read. Like the rest of the api it has no login: anyone who can reach the api can list those names, so keep the api on a trusted network, as the [README](../README.md) says for phones on the LAN. The **Library** reads and writes notes inside the learning folder only; hidden folders (`.tutor/`, `.trash/`) and links that lead out of it are never reachable from the app.

### Encryption

Everything saved from the app lives in one SQLite database. The API keys in it are unreadable without the master key:

- **Each API key** is sealed in its column with AES-256-GCM, bound to its provider and URL: copied to another row, it no longer decrypts.
- **The file itself** is plain SQLite, created with mode `0600` (only its owner reads it), with deleted rows overwritten (`secure_delete`). Until 0.2 the whole file was also encrypted with SQLCipher; the Rust api dropped it (a C library with OpenSSL), and nothing else in the file is secret from the computer's own user.
- The sealing key is derived from one **master key** (HKDF-SHA256, a separate key per purpose). It is never stored in the database. The api looks for it in this order:
  1. `VT_SECRET_KEY`: servers, Docker secrets, or one key shared by several installs.
  2. `VT_SECRET_KEY_FILE`, if the file exists.
  3. The **OS keyring** (GNOME Keyring or KWallet, Windows Credential Manager, macOS Keychain), as `voice-tutor` / `master-key`. Created on first start: on a desktop the key never touches the disk in the clear.
  4. A new `VT_SECRET_KEY_FILE` (mode `0600`, never overwritten): containers have no keyring.

The api logs where the key came from, never the key. With the wrong key, it refuses to start and says which key it tried.

**Back up the key.** Without it the saved API keys are lost: the fix is to move `voice-tutor.db` away and enter them again. To read the key from the GNOME keyring: `secret-tool lookup service voice-tutor username master-key`.

**One `./data` for Docker and `just dev-api`?** Docker has no keyring, so it would create its own key file. Put one key in `.env` for both: `VT_SECRET_KEY=$(cargo run -q -p vt-api --bin vt-api -- generate-key)`.

**Upgrading from 0.2.** The 0.2 database (SQLCipher) cannot be read by this api. At its first start it moves the file aside, as `voice-tutor.db.sqlcipher-v0.2` beside it (`.1`, `.2`… if that name is taken), logs a warning, and makes a new database: the providers, keys, learner profile and voice choices saved in the app are entered again. The learning folder, the downloaded models and the master key are not touched. **The way back to 0.2:** close the app; delete `voice-tutor.db-wal` and `voice-tutor.db-shm` if they are there; copy `voice-tutor.db.sqlcipher-v0.2` over `voice-tutor.db` (and `voice-tutor.db.sqlcipher-v0.2-wal` and `-shm`, if present, to `voice-tutor.db-wal` and `-shm`); then reinstall 0.2 (it opens the old file with the same master key).

### Network: certificates and proxies

The api calls providers over HTTPS with the computer's own trust store, so a company proxy or an antivirus that inspects HTTPS works once its root certificate is installed in the system:

- **Linux and Docker:** `SSL_CERT_FILE` (a PEM bundle) or `SSL_CERT_DIR` (a folder of certificates), else the system bundle (`/etc/pki/tls/certs`, `/etc/ssl/certs`; the Docker image has Debian's `ca-certificates`). A file that cannot be read is logged once, with its reason, when the api starts.
- **Windows and macOS:** the system's certificate store (the Windows store, where antivirus and company roots go; the macOS keychain).

Proxies: `HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY` and `NO_PROXY` (upper or lower case: `https_proxy`…), as most tools read them. On Windows, with none of them set, the system proxy of **Settings → Network → Proxy** (the user's Internet Settings) is used: one address for everything, or separate `http=` and `https=` entries. A SOCKS-only system proxy is not used.

### Voice setup

Both directions of speech run on your machine in one [Speaches](https://speaches.ai) server, so your voice never leaves it: faster-whisper turns what you say into text, and [Kokoro](https://huggingface.co/hexgrad/Kokoro-82M) (82M parameters, on ONNX Runtime) gives the tutor its voice. One command:

```bash
just voice        # = docker compose --profile cpu up -d --wait stt-cpu
```

It starts Speaches on `127.0.0.1:8000` and returns once it is healthy. Compose passes `VT_STT_MODEL` and `VT_TTS_MODEL` to Speaches as `PRELOAD_MODELS`, so the first start downloads both (~340 MB for speech recognition, ~355 MB for the voice) into `data/models`; later starts find them there. Other models are downloaded from **Settings → Voice**, which shows the progress and can cancel or remove them. Change either model in `.env` and run `just voice` again: Compose recreates the container and Speaches fetches the new one. Follow a download with `docker compose logs -f stt-cpu`.

On a Speaches you run yourself, download a model with `SPEACHES_BASE_URL=http://localhost:8000 uvx speaches-cli model download <model id>`.

**One-time re-download.** The models used to live in the `stt-models` Docker volume. They now live in `./data/models`, a folder the api and Speaches share, so the ~700 MB of defaults are downloaded again once on the first start. Then remove the old volume: `docker volume rm voice-tutor_stt-models` (`compose.yaml` names the project `voice-tutor`, whatever the folder is called).

**Settings → Voice** in the app checks each part (`GET /v1/speech/status`) and says what to run.

To try everything on your phone with a cloud chat model, `just dev-phone` runs `voice`, then `dev-api` and `dev-lan` together.

How a spoken turn travels:
- **You speak.** Press the microphone in **Practice**: the UI streams PCM16 at 16 kHz over `/ws/session` while you speak and sends `input.commit` when you press it again; the api wraps the audio as WAV and calls `POST {VT_STT_BASE_URL}/audio/transcriptions` with `language=en`.
- **The tutor answers out loud** (the **Voice on** button in Practice, remembered per device). As the reply streams from the chat model, each complete sentence goes to `POST {VT_TTS_BASE_URL}/audio/speech` (`response_format=pcm`), and its audio is forwarded to the UI as binary frames while the next sentence is still being written. The tutor starts talking after one sentence, not after the whole reply.
- **You interrupt** with the stop button, a new message or the microphone: the api cancels the reply and its voice, and the UI silences what was already queued.
- **Or call** (**Call** in Practice): no buttons between turns. The app listens all the time and sends what you said after ~1 s of silence; talk over the tutor and it stops. An orb follows whoever is talking, captions show the last exchange, and the corrections wait in the chat until you hang up. Voice activity detection (Silero VAD) runs in your browser, so the api only ever receives speech. Headphones work best; with speakers, echo cancellation keeps the tutor from interrupting itself.

Each reply shows its latency: `heard` (speech recognition), `first word`, `first sound` and `reply`. **Voice to voice**, the Phase 0 target (< 1.5 s), is `heard + first sound`.

### GPU speech recognition (whisper.cpp)

On Linux with an AMD or Intel GPU, speech recognition can run on the GPU through [whisper.cpp](https://github.com/ggml-org/whisper.cpp) built with Vulkan, instead of Speaches on the CPU:

```bash
just voice gpu    # = docker compose --profile cpu --profile gpu up -d --wait stt-cpu stt-gpu
```

Speaches still serves the tutor's voice and stays the fallback. `stt-gpu-model` downloads `VT_STT_GPU_MODEL` (~250 MB) into `data/models` first, then `stt-gpu` serves it on `127.0.0.1:8002`. Pick **whisper.cpp · GPU** in **Settings → Voice**; the GGML models it offers are downloaded and removed there like the others, and the server loads the one you pick. If the GPU server is stopped, the conversation goes on with Speaches and shows one warning. `just up amd` starts it too. Hardware notes and a known caveat: [hardware](hardware.md#gpu-speech-recognition-linux).

### Chat model providers

Register providers in the app under **Settings → Language model**, then give each AI task (the conversation, the corrections) a provider and a model. A key is entered once per provider and used by every task that picks it; the same preset can be registered more than once (two OpenAI-compatible servers, two OpenAI keys).

The `VT_LLM_*` variables describe one more provider, listed in the app as "<preset> (environment)": built in, read-only, its key never stored. Until you save something in the app the conversation uses it with `VT_LLM_MODEL`, and the corrections follow the conversation. **Reset** deletes everything saved in the app and goes back to it.

| `VT_LLM_PROVIDER` | Base URL | API key | Notes |
|---|---|---|---|
| `ollama` | `http://localhost:11434` (from the Docker api: `http://host.docker.internal:11434`) | no | Models you pulled with Ollama. `/v1` at the end is accepted too |
| `ollama_cloud` | `https://ollama.com` | yes, from [ollama.com/settings/keys](https://ollama.com/settings/keys) | Free tier with usage limits |
| `openai` | `https://api.openai.com/v1` | yes | |
| `anthropic` | `https://api.anthropic.com` | yes | Messages API |
| `gemini` | `https://generativelanguage.googleapis.com/v1beta/openai` | yes, from [Google AI Studio](https://aistudio.google.com/apikey) | Gemini's OpenAI-compatible endpoint; free tier with usage limits |
| `openai_compatible` | yours, usually ending in `/v1` | if the server asks | llama.cpp (the Compose default), LM Studio, vLLM, OpenRouter, Groq... |
| `anthropic_compatible` | yours, without `/v1` | if the server asks | Any server that speaks the Anthropic Messages API |

How the keys are handled:
- They go from the UI to the api once, are stored [sealed](#encryption) in the database (`./data` is gitignored) and never come back: the UI only learns *whether* a key is saved and its last four characters.
- A saved key is only sent to the URL it was saved with, by the provider it was saved for. Change the URL and you type the key again.
- A key a provider repeats in an error message is removed before the message is shown or logged.
- The api never falls back to `OPENAI_API_KEY`, `ANTHROPIC_API_KEY` or other credentials in its own environment.
- `DELETE /v1/llm/settings` (**Reset** in the app) deletes the saved providers and tasks, keys included; their bytes are overwritten in the file.

### Local mode (the all-in-one app)

The all-in-one desktop app starts the api itself and gives it every variable it needs: there is no `.env` to edit. It runs the api with its working folder in the app's data folder, removes every inherited `VT_*` variable (in any letter case, since the api reads them that way), and sets these. The data folder is `~/.local/share/io.github.generalerdon.voicetutor` on Linux and `%APPDATA%\io.github.generalerdon.voicetutor` on Windows.

| Variable | The app sets |
|---|---|
| `VT_HOST` / `VT_PORT` | `127.0.0.1` and a free port picked at each start |
| `VT_LOCAL_ENGINES_DIR` | the installed app's `engines/` folder (with `just desktop-local`, the repository's `.engines/`) |
| `VT_SPEECH_MODELS_DIR` | `models/` in the data folder: every downloaded model, the chat models included, in the Hugging Face cache layout |
| `VT_LOG_DIR` | `logs/` in the data folder. The app adds `api-console.log` there (the api's console, rotated at 5 MiB); the Failed screen's **Open logs folder** opens it |
| `VT_DATABASE_URL` | `voice-tutor.db` in the data folder |
| `VT_SECRET_KEY_FILE` / `VT_KEYRING` | `secret.key` in the data folder / `true`: the master key goes to the OS keyring when there is one, else to that file ([encryption](#encryption)) |
| `VT_NOTES_DIR` | `Documents/voice-tutor`, so Obsidian can open it (`notes/` in the data folder when the system has no Documents folder). **Settings → Learning** can choose another |

What local mode changes in the api:
- **The engines.** The api starts `llama-server` in router mode (the tutor's voice, Kokoro, and the installed local chat models) and `whisper-server` (only once a recognition model is installed), each on a free `127.0.0.1` port. A crashed engine is started again after 1, 2, 4, 8, 16 then 30 s; after five failures in ten minutes it is reported as stopped, and the next request that needs it tries once more. The router's model list (`models.ini`) and its caches live in `run/` in the data folder.
- **The router's key** is new at every api start and reaches the router in its environment (`LLAMA_API_KEY`), never on its command line; its model instances inherit it. Inherited `LLAMA_*` variables are removed, so your own llama.cpp settings never reach it. `whisper-server` has no key option: loopback and a random port protect it.
- **Paths.** `whisper-server` runs in the models folder and gets model paths relative to it, which are always ASCII: on Windows it reads its arguments in the ANSI code page, so a user name with accents would otherwise break it. The router's model list cannot hold a path with `;` or `#`: with a data folder like that, the voice and the local chat models fail with an error that names the path.
- **The models.** The `VT_STT_*`, `VT_TTS_BASE_URL`, `VT_TTS_MODEL`, `VT_TTS_VOICE`, `VT_LLM_PROVIDER`, `VT_LLM_BASE_URL`, `VT_LLM_MODEL` and `VT_LLM_API_KEY` variables do not apply. Speech recognition is whisper.cpp (`ggml-small.en-q8_0.bin` until another is chosen in Settings → Voice), the voice is Kokoro on llama.cpp (`af_heart` until another is chosen), and the chat model's built-in provider is **This computer**: the router, listing the installed local chat models. `VT_TTS_SPEED` and `VT_MAX_TURN_S` still set the defaults.
- **Routes.** `GET /v1/system` (the hardware report and the [recommendation](hardware.md#what-the-first-run-recommends)) and `GET`/`POST /v1/setup` (the first run) exist only in local mode; the Docker flavour answers 404.
- **The `Host` check.** The api answers only requests whose `Host` is `127.0.0.1` or `localhost` (the port is not checked), so a page on another name that resolves to `127.0.0.1` (DNS rebinding) gets nothing. CORS and the WebSocket origin check stay as above.
- **Stopping.** The api stops when its stdin closes, a pipe the app holds; a crash of the app closes it too. It gives open connections up to 12 s, so an open conversation writes its note, within the 15 s the app waits before it ends the whole process tree.

## pron (`vt_pron.config.Settings`)

Own prefix, `VT_PRON_`, so both services can share one `.env` without clashing (`VT_PORT` is the api's).

| Variable | Type | Default | Description |
|---|---|---|---|
| `VT_PRON_HOST` / `VT_PRON_PORT` | str / int | `127.0.0.1` / `8001` | Bind address of `vt-pron`. The Docker image sets `0.0.0.0:8001`; keep `VT_PRON_BASE_URL` in sync if you change it |
| `VT_PRON_LOG_LEVEL` | as `VT_LOG_LEVEL` | `INFO` | Logging level |

## Docker Compose only

Read by `compose.yaml` to configure third-party containers; the api and `pron` ignore them.

| Variable | Default | Description |
|---|---|---|
| `VT_LLM_HF_REPO` | `ggml-org/gemma-3-4b-it-GGUF` | GGUF repository llama.cpp downloads on first start (`cpu`, `amd` profiles). 12–16 GB GPU: `ggml-org/gemma-3-12b-it-GGUF` |
| `VT_LLM_CTX_SIZE` | `8192` | llama.cpp context size. Bigger costs VRAM/RAM for the KV cache |

llama.cpp serves the model under the name in `VT_LLM_MODEL`, so the api and the server always agree.
