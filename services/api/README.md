# vt-api

The api, in Rust (axum on tokio): the realtime voice session (`/ws/session`), the teacher, the
providers and their settings, the learning folder and its note-taker, speech models, and, in the
all-in-one app, the local engines. It also serves the built UI (`VT_UI_DIR`) for the browser and
home-lab mode. One binary for the desktop app, the Docker image and, next, Android.

```bash
just dev-api                                   # cargo run, on 127.0.0.1:8080 (VT_HOST / VT_PORT)
cargo run -p vt-api --bin vt-api -- openapi    # the OpenAPI document (apps/desktop/openapi.json)
cargo run -p vt-api --bin vt-api -- generate-key   # a new master key, for VT_SECRET_KEY
cargo test -p vt-api --locked                  # its tests (`just test-api-rs`: with coverage)
```

Its contract is `apps/desktop/openapi.json`, which it serves as it is and its tests hold it to.
Layout and layers: [docs/architecture.md](../../docs/architecture.md#repository-layout);
conventions and tests: [docs/development.md](../../docs/development.md#code-conventions); its
variables: [docs/configuration.md](../../docs/configuration.md#api-servicesapisrcconfigrs).
