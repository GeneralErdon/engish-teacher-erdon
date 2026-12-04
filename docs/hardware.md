# Hardware, GPUs and remote access

## What actually needs a GPU?

| Service | GPU needed? | Notes |
|---|---|---|
| `llm` | **Strongly recommended** | The only heavy component. A 12–14B model at Q4 needs ~8–10 GB VRAM. |
| `stt` | Optional | Whisper `large-v3-turbo` is fast on GPU; `small`/`base` run fine on CPU with lower accuracy. |
| `tts` | No | Kokoro (82M params) runs faster than real time on a modern CPU. |
| `pron` | No | wav2vec2 phoneme inference on a few-second clip takes well under a second on CPU. |
| `api`, `ui`, `desktop` | No | |

So "the AMD problem" is really an **LLM (and optionally STT) problem**, not a voice problem. Ollama and llama.cpp only serve text; speech goes through `stt` and `tts`.

## Profiles

| Profile | LLM | STT | Platforms |
|---|---|---|---|
| `cpu` | llama.cpp server (CPU, small model) | Speaches CPU (`small.en`) | All |
| `nvidia` | Ollama (CUDA) | Speaches CUDA (`large-v3-turbo`) | Linux, Windows via WSL2 |
| `amd` | llama.cpp server built with **Vulkan** (`/dev/dri` passed through) | Speaches CPU, plus `stt-gpu`: whisper.cpp built with Vulkan, selectable in Settings → Voice | **Linux only** |
| `external` | Your native Ollama / LM Studio at `http://host.docker.internal:<port>/v1` | Speaches CPU | macOS, Windows + AMD, anyone who already runs a model server |

### Why not Ollama in Docker for AMD?

You can: `ollama/ollama:rocm` with `/dev/kfd` and `/dev/dri` works on Linux **if** the ROCm version inside the image supports your GPU. RDNA 4 (e.g. RX 9060 XT, `gfx1200`) support depends on the ROCm release, so check AMD's compatibility matrix for your exact card. **Vulkan has no such dependency**, which is why it is the default for the `amd` profile. Do not use `HSA_OVERRIDE_GFX_VERSION` as a workaround: it can load code on unvalidated hardware.

### Why `external` for macOS and Windows + AMD?

- Docker on macOS has **no GPU access**, so run Ollama/LM Studio natively to use Metal.
- Docker on Windows exposes NVIDIA GPUs through WSL2, but **AMD GPUs are not reliably available** inside containers. Run LM Studio (Vulkan backend, works on most AMD cards) or Ollama (if your card is on its supported list) natively on Windows and point voice-tutor at it.

On Linux, the `api` service needs this to reach the host (Docker Desktop adds it automatically; `compose.yaml` already includes it):

```yaml
extra_hosts:
  - "host.docker.internal:host-gateway"
```

## GPU speech recognition (Linux)

`stt-gpu` runs whisper.cpp with Vulkan, so any GPU with a Mesa driver (RADV for AMD, ANV for Intel) can transcribe, with no ROCm and no per-vendor image. It needs `/dev/dri`, so it is **Linux only**: Docker on Windows and macOS exposes only NVIDIA GPUs. The all-in-one desktop app runs the same engine natively, on Linux and Windows ([below](#what-the-first-run-recommends)).

The Vulkan drivers are the Mesa ones inside the image, not the host's, and they must support your GPU. Check it once the server runs, as you would with `vulkaninfo`: `docker compose logs stt-gpu` names each GPU whisper.cpp found, under `ggml_vulkan: Found N Vulkan devices:`. No device, or only `llvmpipe` (a software renderer), means the image's Mesa does not drive your GPU: report it and use Speaches.

- **Radeon RX 9060 XT:** `just up amd` (or `VT_PROFILE=amd`) starts it with the chat model on the same GPU.
- **Intel Arc iGPU:** `VT_PROFILE=cpu` and `just voice gpu`, with a cloud or external chat model.

Then pick **whisper.cpp · GPU** in **Settings → Voice** and compare the `heard` times with Speaches.

**Caveat.** The pinned whisper.cpp image, like every older tag, is built from a Dockerfile without `-DGGML_NATIVE=OFF`, so its CPU code may target the CPU of the machine that built it. whisper.cpp's Dockerfile builds with `-DGGML_NATIVE=OFF` (and adds `libegl1`) from commit `231638a` (2026-10-26). Its `main-vulkan-<sha>` tags qualify for the project's 7-day rule from 2026-11-02, and the pin moves to one then. Until then, if `docker compose logs stt-gpu` shows `Illegal instruction`, report it and use Speaches, or build the image locally from whisper.cpp's `.devops/main-vulkan.Dockerfile`.

## Suggested models by VRAM

| VRAM | Chat model (Q4) | STT |
|---|---|---|
| CPU only | 3–4B instruct | `small.en` |
| 8 GB | 7–8B instruct | `large-v3-turbo` |
| 12–16 GB | 12–14B instruct (e.g. Gemma 3 12B, Qwen3 14B or newer equivalents) | `large-v3-turbo` |

Always leave ~2 GB of headroom when STT shares the GPU with the LLM.

## What the first run recommends

The all-in-one desktop app needs no profile. Its engines, llama.cpp and whisper.cpp, are Vulkan builds: they use an AMD, NVIDIA or Intel GPU, integrated ones included, and fall back to the CPU by themselves. Its first-run screen shows this computer's GPUs, RAM and free disk, and recommends where the chat model runs: **on this computer**, in one of three sizes, or **an API**. The learner confirms with one click, or picks the other option. The voice is always on this computer (Whisper small for speech recognition and Kokoro for the tutor's voice, about 0.5 GB).

**The GPUs** are exactly the devices the engines will use: `llama-server --verbose --list-devices` reports each one's name, total memory and free memory.

**The sizes** are Gemma 3 instruct models, Q4_K_M:

| Size | Model | File | Free GPU memory it needs |
|---|---|---|---|
| small | Gemma 3 1B | 769 MiB | 2305 MiB |
| medium | Gemma 3 4B | 2374 MiB | 3910 MiB |
| large | Gemma 3 12B | 6962 MiB | 8498 MiB |

**The rule** (`services/api/src/vt_api/domain/recommend.py`):
- A size fits a GPU when its file plus 1.5 GB (1536 MiB) fits in that GPU's **free** memory. The margin holds the context, the voice and room for the desktop.
- **An integrated GPU**, one that shares the system's memory (such as Intel Lunar Lake), is capped at **medium**, even when large would fit. Shared memory is slower, and a larger model would hurt voice-to-voice latency.
- **Several GPUs:** the one that gives the largest size.
- **No GPU, or none where even small fits:** the recommendation is **an API**. "On this computer" still offers the small size, marked "may be slow on this computer".

Free disk is shown but does not change the recommendation: it is checked before each download instead, and one that cannot fit is refused before it starts. RAM only helps tell an integrated GPU apart, below.

**Integrated or discrete?** ggml's Vulkan backend says it in `--verbose` output: `uma: 1` means the GPU shares the system's memory (the maintainer's Lunar Lake laptop reports it). Where a build does not say, a GPU that reports half the system's RAM or more counts as integrated.

## Remote access

Browsers require a **secure context** for `getUserMedia`: `http://localhost` works, `http://192.168.x.x` does not.

**While developing:** `just dev-api` + `just dev-lan` serve the UI on `https://<your IP>:1420` with a self-signed certificate (accept the warning once on the phone), and Vite forwards the api, which keeps listening on localhost.

**Option A: Caddy with a local CA (LAN)** *(Phase 3, not available yet: the `https` profile is still a TODO in `compose.yaml`)*
```bash
docker compose --profile cpu --profile https up -d
```
Caddy issues a certificate from its internal CA. Install Caddy's root certificate on each client device once (instructions printed in the logs).

**Option B: Tailscale**
```bash
tailscale serve --bg 8080
```
Gives you a valid HTTPS URL inside your tailnet with no certificate setup.

Do not expose voice-tutor to the public internet: it has no authentication.
