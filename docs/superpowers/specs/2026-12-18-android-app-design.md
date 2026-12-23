# The Android app with the api inside (project 2)

Status: draft, 2026-12-18. Follows the Rust api (`2026-12-10-rust-api-design.md`, merged into `develop` as PR #75). Decisions marked **(my call)** are the builder's, open to correction.

## Intent

A phone works with no computer. The learner opens the Android app, talks to the tutor and hears it answer, and the notebook and library live on the phone. The reason the api was rewritten in Rust is so that this app can run the same api inside itself.

The maintainer's phone is a Poco X7 Pro (Dimensity 8400-Ultra, 8 or 12 GB of RAM, Android 15, HyperOS 2). They will not debug over USB. They will install an APK from GitHub now and then and paste back what the app reports. An Android emulator on the laptop is the fallback if that gets tedious.

## Goals

- **Two modes, chosen in Settings → Backend** (the maintainer chose option A):
  - **This phone:** the api runs inside the app. Notebook, library, settings and keys live on the phone. Conversation uses an API key, through any provider the api already supports (OpenAI, Anthropic, Gemini, Ollama Cloud, OpenAI- or Anthropic-compatible). The voice (Kokoro) and speech recognition run on the phone.
  - **Another server:** exactly today's client app, kept because it already exists. Everything comes from a voice-tutor backend on the network (a Docker server), including its notebook. The maintainer does not need the phone to reach the desktop all-in-one app (2026-12-18), which listens on loopback only and stays that way.
- **No model downloads on the phone's own backend.** The small models ship inside the APK; big chat models are reached through an API key.
- **The phone's own numbers without a cable:** a speed check in Settings that times the voice and recognition on the device and lets the learner copy the result.
- **Tested without the phone:** CI and the builder check the app on an Android emulator: it starts, the api runs inside it, Kokoro speaks, the recognizer transcribes.

## Non-goals

- Reaching the desktop all-in-one app from the phone (it would need LAN listening and authentication on the desktop).
- Syncing the phone's notebook with the PC's. The two modes keep separate data; what is practised in "this phone" mode does not appear on the PC. Sync may become its own project later.
- Pronunciation scoring on the phone (the `pron` service stays Python, desktop and Docker only). The pronunciation features are hidden in "this phone" mode.
- Local chat models on the phone (llama.cpp), model downloads, and the local-mode engines (llama.cpp, whisper.cpp). Their screens are hidden in "this phone" mode.
- Conversations with the screen off or the app in the background. Android may stop the app there; the conversation ends as when the app is closed.
- The Play Store (its 200 MB base APK limit, app bundles, store listing). Distribution is the APK on GitHub releases, as today.
- iOS.

## Anti-goals

- A phone app that quietly sends the learner's voice to a server in "this phone" mode. Speech is recognised and spoken on the device; only the conversation text goes to the provider whose key the learner set.
- Other apps on the phone reaching the api's notebook or using the learner's API key through the api's loopback port.
- A recognizer that tidies up the learner's mistakes before the tutor sees them ("I goed" heard as "I go"). The tutor's corrections depend on hearing what was said.
- A desktop or Docker regression. The desktop all-in-one, the client app and Docker keep working as they do.

## Constraints

- From the Rust api's spec: no C dependencies beyond `ring` and `libsqlite3-sys` (the APK cross-compiles with the NDK); dependencies at least 2 weeks old, pinned exactly; idiomatic Rust.
- Testing roles as in the Rust api: the implementer writes only implementation code; a testing agent writes all tests (RED first, then audit), including integration tests and e2e on key flows.
- APK: arm64 only (`aarch64-linux-android`), minSdk 24 as today, targetSdk 37.
- API keys only in the app's encrypted settings, never in configs, logs or commits.

## Approaches

The approach is about how the app runs the api.

1. **The api as a library inside the Tauri app (chosen).** The Android app links `vt-api` and starts it in its own process, on a loopback port. The web UI talks to it over HTTP and WebSocket, as it talks to a PC today. The UI barely changes, and "another server" is just a different URL. It needs the Tauri crate in the root workspace, the phone's certificate store through JNI, and the master key in the Android Keystore.
2. **The UI talks to the api through Tauri's IPC instead of HTTP.** No port, but the UI's whole transport (HTTP and WebSocket, also used for the remote server) would be rewritten for nothing the learner sees. Rejected.
3. **The api as a separate executable the app launches.** Since Android 10 an app cannot run binaries from its data folder; it would have to be shipped disguised as a `lib*.so` and the system kills it at will. More fragile than 1 with no gain. Rejected.

The maintainer chose 1 on 2026-12-18.

## The design

### The app and the api

- **One workspace.** The Tauri crate (`apps/desktop/src-tauri`) joins the root Cargo workspace so the phone build links `vt-api` as a library. The desktop's `panic = "abort"` release profile and Tauri's system libraries must not leak into the api's CI jobs: the builder settles how (per-package profile settings, CI job filters). The desktop all-in-one keeps running `vt-api` as a separate process, as today.
- **A new feature, `embedded-backend`, built for Android only.** It starts the api inside the app with `vt_api::server::start_with`, on `127.0.0.1` and a free port, before the web view loads, and stops it when the app's process ends. It reuses the desktop's `local-backend` protocol so the UI is shared: the Tauri command `local_backend` answers with `choice` (`this_phone`, or `another_server`; see the rulings below), `state`, `url` and `server`. The UI's `resolveBackendUrl` already handles that shape.
- **The phone profile of the api.** The api gets a configuration for running embedded:
  - The engines, model downloads, hardware probe and folder browser are off. Their ports already exist (`ProcessLauncher`, `Engines`, `SystemProbe`, `FolderBrowser`): Android gets implementations that report "not available here", and the UI hides those screens when the api says so. **(my call)** The api tells the UI through the capabilities it already reports (`/v1/system` or equivalent), not through a separate "is phone" flag.
  - Data lives in the app's private storage (`Context.getFilesDir()`, passed in by the shell): the settings database, notebook and library. **(my call)** The notebook is not a folder the learner browses with other apps; exporting it can come later.
- **A per-launch token.** Any app on the phone can open a connection to a loopback port. In embedded mode, the api requires a random token, made at each launch, on every request: a header on HTTP and a query parameter on the WebSocket. The shell hands it to the web view with the backend's address. Requests without it get `401`. Desktop and Docker are unchanged. **(my call)** This is the one api change outside the phone's own adapters that the anti-goals require.
- **Trust.** rustls' platform verifier is initialised from the app's Android context (JNI), so TLS to providers trusts the phone's certificate store, replacing the bundled Mozilla roots (roadmap item).
- **Keys.** The settings database's master key is wrapped by a key in the Android Keystore and stored wrapped in private storage, in place of the plain `secret.key` file the desktop uses. On Android there is no OS keyring for `keyring-core`. **(my call)** The Keystore part is done on the Kotlin side of the app and the unwrapped key is handed to the api at start.
- **Lifecycle.** The api lives as long as the app's process. The app does not run a foreground service. Android may kill a background app without warning, which would lose the conversation's note, so **(my call)** the UI ends an open conversation the normal way (as the learner hanging up: the note is written) when the app goes to the background, and starts a new one on return. A short switch to another app therefore ends the conversation. If the process is killed anyway, the UI shows the "connection lost" state it has for a server that went away.

### Speech on the phone

- **Two new adapters**, behind the existing ports `TextToSpeech` and `SpeechToText`, used in "this phone" mode instead of Speaches, OpenAI or whisper.cpp:
  - **Voice: Kokoro on device.** Kokoro 82M through RTen (pure-Rust ONNX runtime), phonemes from loqui-g2p (pure-Rust misaki port, no espeak-ng), as the spike did. It streams PCM16 sentence by sentence, at the api's `OUTPUT_SAMPLE_RATE_HZ`, as the other voices do. The voice list is Kokoro's English voices; voice and speed settings work as on desktop.
  - **Recognition on device.** A small English recognizer in pure Rust, chosen by a measurement (below).
- **The models ship in the APK** as assets, read from the APK or extracted once to private storage on first start (builder's choice). No network fetch. Target APK size: about 150–250 MB.
- **Memory.** The spike peaked at 750 MB on the laptop with f32 Kokoro. The phone build uses a quantized Kokoro (int8 or f16, whichever RTen runs correctly), aiming for well under 500 MB for the api with both models loaded. Models load on first use, not at app start.
- **The bar on the phone (my call):** the voice's first audio within 1 s of a sentence being ready and a real-time factor under 0.5; recognition of a 5-second turn within 1.5 s. If the speed check misses it, in order: more threads, a smaller quantization, f32 Kokoro with the memory target raised to 800 MB (the phone has 8 GB or more). A cloud voice through the learner's key is not a fallback in this project (anti-goal).
- **Choosing the recognizer.** Before building the adapter, a measurement on the laptop, recorded in this spec:
  - **Candidates:** Moonshine tiny and base, and Whisper tiny and base (English). Prefer running them on RTen, so the app carries one ML runtime; another pure-Rust runtime (burn, as the spike's `speech-to-text` crate uses) is acceptable if RTen cannot run a candidate.
  - **The test set:** the maintainer cannot record clips (2026-12-18), so it is built from three sources, none committed to the repo (a script fetches or generates them):
    - **Learner mistakes, native-sounding:** Kokoro's English voices speaking about 30 sentences with typical learner mistakes ("I goed to the park", "she don't like it", "yesterday I eat pizza", "more better", missing articles), plus as many correct sentences.
    - **Learner mistakes, Spanish accent:** the same sentences spoken by Kokoro's Spanish voices (`ef_dora`, `em_alex`, `em_santa`), which read English text with a Spanish accent: the closest stand-in for the maintainer's own voice.
    - **Real non-native speech:** clips of Spanish-speaking learners of English from a public corpus whose licence allows this use: L2-ARCTIC (CC BY-NC 4.0, read speech, Spanish speakers included) for accent robustness, and a learner-speech corpus with transcribed grammar mistakes (such as Cambridge's Speak & Improve) if its licence allows. The builder checks each licence before using it. No audio is taken from YouTube or similar sites (their terms forbid it, and the transcripts would not be exact).
  - **Later, real evidence:** once the APK has the recognizer, the speed check also offers "read these 5 sentences", showing what was heard, so the maintainer's own voice confirms the choice without a cable.
  - **The rule:** the smallest model that keeps the mistakes as spoken in at least 90 % of the error sentences (both Kokoro sets and the corpus clips that have them), with word error rate on correct sentences no worse than Moonshine tiny's, and under 300 MB resident. If none keeps the mistakes, the spec records that and the maintainer decides before the adapter is built.

### Settings → Backend on the phone

```
Backend
( ) This phone          ready · 127.0.0.1
( ) Another server      [ 192.168.0.10:8080      ] [Check]
```

- First start: "This phone", with Settings → AI provider asking for an API key before the first conversation. Without a key, the practice screen says so and links to the setting.
- Switching modes reloads the app, as on desktop.
- The client APK (`tauri.client.conf.json`, UI only) is replaced by this app: the phone app has both modes, so one APK is enough. **(my call)**

### The speed check

Settings → About gets "Check this phone's speed". It runs on the phone's own api and shows, and copies as plain text:

- the device model, Android version, RAM and the app's version;
- the voice: time to load Kokoro, time to the first audio of a fixed sentence, and the real-time factor;
- recognition: time to load, time to transcribe a fixed 5-second clip, and the text heard;
- the app's resident memory after both.

The maintainer pastes this into the conversation; it fills in "The phone's own numbers" below.

### Testing

- **Unit and integration tests** for the new adapters, the embedded start and stop, the token, and the phone profile, on Linux like the rest of the api. The speech adapters are tested against the real models in the engines CI job's style (cached models), with goldens recorded on the laptop.
- **The recognizer measurement** is a test-like program, kept in the repo, so its numbers can be re-run.
- **Emulator e2e in CI:** an x86_64 Android emulator boots the APK built for `x86_64-linux-android` (in addition to the release arm64 build). A key flow runs in it: "this phone" mode starts, a typed turn gets a scripted reply from a stand-in provider, the voice plays, and a recorded clip is transcribed. The builder settles the harness (Tauri's WebDriver support on Android, or driving the web view through adb and the api).
- **The APK on GitHub (my call):** each milestone ends with a GitHub **prerelease** (tag `android-m<N>`, never marked latest, so the desktop downloads and `release.yml`'s fixed names are untouched) with the APK attached as a plain file the phone can download without logging in, and a list of what to try. A small workflow, run by hand from the milestone's branch, builds and publishes it; the builder pushes that branch and runs it.

### The phone's own numbers

From the speed check on the Poco X7 Pro (2412DPC0AG, Android 17, 11312 MB of memory), `android-m2`, 2026-12-23:

| Measure | Result |
|---|---|
| Voice, loading | 0.6 s |
| Voice, first sound | 1.0 s |
| Voice, time per second spoken | 0.40 s |
| Recognition, loading | 0.3 s |
| Recognition of 5.2 s | 0.7 s |
| App's memory after both | 724 MB |

- The voice is computed 2.5 times faster than it plays, so it needs no other build and no more threads.
- The memory is over the 500 MB aimed at, and over the laptop's 475 MB. This phone has room for it (6 %); one with 4 GB may not.
- Of the five sentences read aloud, three kept their mistake. "He have" was tidied into "He has"; "I goed" was heard as "I goled", so a mistake still reached the tutor.

## Left to the builder

- How the Tauri crate joins the workspace without dragging its profile and system libraries into the api's CI.
- Whether models are read from the APK's assets in place or extracted once.
- Int8 or f16 Kokoro, by what RTen runs correctly.
- The emulator e2e harness.
- How the shell passes the files folder and the unwrapped master key to the api (start arguments or a small Tauri plugin).
- Milestones, in the maintainer's order of 2026-12-21: (1) the app runs the api inside, with typed conversation through an API key (done, `android-m1`); (2) live calls: the recognizer measurement, Kokoro and the chosen recognizer on the device, and the speed check ([plan](../plans/2026-12-23-android-m2-live-calls.md)); (3) the emulator e2e in CI and docs. A small chat model on the phone comes last, as a project of its own.

## Rulings during milestone 1

Decisions the builder took while building milestone 1 ([plan](../plans/2026-12-18-android-m1-app-with-api.md)), where this design was silent or had to bend:

- **`this_phone`, not `this_computer` labelled "This phone".** The shared backend state got a third choice, `this_phone`. The UI knows it runs on the phone from that choice alone, so it hides what a phone cannot do (the call, the voice set-up, the local engines) without a capability flag from the api. The Tauri commands keep the desktop's names (`use_this_computer` starts the phone's own api), so the UI's calls are shared.
- **`server::start`, not `start_with`.** The phone's api is the ordinary one, started with its own settings: no engines folder, no speech models folder, no UI folder, the token set, everything under the app's data folder. With no engines folder the api already reports the engines as unavailable, so no Android implementations of the ports were needed in this milestone.
- **The master key is wrapped from Rust, through the app's `KeyVault` Kotlin class.** The shell calls it over JNI at start, makes and wraps a new key when there is none, and passes the opened key to the api in its settings.
- **The prerelease runs on a tag push**, not by hand: pushing `android-m<N>` runs the workflow file of the tagged commit, so it works from the feature branch (a workflow run by hand must already be on the default branch).

## Rulings during milestone 2

### The recognizer: Moonshine base

Measured on 2026-12-23 with `packages/device-speech/examples/measure/` on the laptop: 60 sentences (30 with a mistake) in three English voices and three Spanish ones speaking English, all synthetic. "Kept" is the mistake word for word; WER is on the correct sentences.

| Recognizer | Kept, English voices | WER | Kept, Spanish voices | WER | Memory (peak) |
|---|---|---|---|---|---|
| Moonshine tiny, int8 | 72 % | 1.1 % | 72 % | 1.0 % | 140 MB (147 MB) |
| Moonshine tiny, f32 | 73 % | 0.7 % | 73 % | 0.8 % | 209 MB (263 MB) |
| **Moonshine base, int8** | **78 %** | **1.0 %** | **77 %** | **0.9 %** | **223 MB (247 MB)** |
| Moonshine base, f32 | 80 % | 0.9 % | 78 % | 0.7 % | 374 MB (511 MB) |
| Whisper tiny.en, f32 | 63 % | 1.5 % | 58 % | 1.2 % | 392 MB (443 MB) |
| Whisper tiny.en, f32, prompted with learner English | 62 % | 1.6 % | 62 % | 1.5 % | 412 MB (463 MB) |
| Whisper base.en, f32 | 62 % | 1.0 % | 59 % | 1.0 % | 583 MB (692 MB) |

- None keeps 90 %, so the maintainer decided, on 2026-12-23: **Moonshine base, int8**. In about 90 % of its sentences the transcript still shows a mistake, though not always the one made: "I goed" becomes "I go", "he teached" becomes "He teach". What it does tidy away: "because is" ("because it's") and "they catched" ("They catch").
- Whisper's int8 encoder gives garbage on RTen (measured on an x86 laptop), so only its full-size builds were scored.
- No recordings of real learners were used (L2-ARCTIC and Speak & Improve were not looked into). The "read these 5 sentences" check stands in for them.

### Kokoro's build: q8f16

| Build | Size | WER as Moonshine base hears it | Memory (peak) | Seconds per second of audio |
|---|---|---|---|---|
| **q8f16** | 86 MB | 0 % | 250 MB (398 MB) | 0.33 |
| quantized | 92 MB | 0 % | 253 MB (425 MB) | 0.34 |
| f32 | 326 MB | 0 % | 485 MB (635 MB) | 0.34 |

- The memory includes loqui-g2p with both dialects. With the recognizer it is about 475 MB, just under the 500 MB limit: the phone's own number decides.
- `scripts/device_models.py` changes two things in these files so that RTen can run them: an operator only Microsoft's runtime has, and one sample of a window whose exact zero made all the audio NaN. The script explains both.

### The whistle in `android-m2`

- The maintainer heard a whistle behind every voice: a steady tone at 4800 and 9600 Hz, about 23 dB over the sound around it. Kokoro's export takes the angle of a negative number with an imaginary part of exactly zero as -180 degrees instead of +180. RTen gives that exact zero; the rounding of Microsoft's runtime hides it.
- `scripts/device_models.py` reorders the inputs of two nodes, which corrects the angle. The tone falls by about 15 dB in the 28 voices, under what Microsoft's runtime leaves, and the voice is about 1.6 dB louder, as it should be.
- The recognizer heard every sentence right with the whistle in it, so word error rate says nothing about how a voice sounds.
