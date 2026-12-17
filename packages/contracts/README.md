# vt-contracts

The HTTP bodies and WebSocket events the api and the UI share, as serde types: one Rust type per
message, with the JSON the UI reads. The UI's TypeScript types come from
`apps/desktop/openapi.json` (`just types`), the contract these types are tested against.

| Module | Contents |
|---|---|
| `ws.rs` | The WebSocket protocol: client and server events, tagged by `type` |
| `health.rs` | The `/healthz` answer |
| `audio.rs` | Audio format constants (sample rates, frame size) |
| `llm.rs`, `speech.rs`, `learner.rs`, `library.rs`, `notebook.rs`, `local.rs` | The REST bodies of each area |
| `validate.rs` | Request bodies checked with the errors the UI shows (`loc`, `type`, `msg`) |
