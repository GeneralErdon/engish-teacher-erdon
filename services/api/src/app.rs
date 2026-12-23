//! The app: every route, the error answers, CORS, the trusted hosts (local mode) and the UI.
//!
//! Requests are routed as Starlette's router routed them, not as axum's: routes are tried in the
//! order the Python app registered them; a path that matches with another method answers 405
//! naming only the first such route's method; a path that matches only with or without a
//! trailing slash answers a 307; and with the UI mounted at `/`, every path no route fully
//! matches goes to the UI's files.

use std::fmt::Write as _;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use futures::FutureExt;
use http::header::{ALLOW, CONNECTION, CONTENT_TYPE, HOST, LOCATION};
use http::{HeaderValue, Method, StatusCode};

use crate::config::Settings;
use crate::container::Container;
use crate::http::body::PathParams;
use crate::http::cors::Cors;
use crate::http::errors::{ApiError, Unhandled, text_response};
use crate::http::token;
use crate::http::ws::{self, Conversations};
use crate::http::{
    health, hosts, learner, library, llm, local, notebook, openapi, speech, static_ui,
};
use crate::secret::Secret;

/// What a route does.
#[derive(Debug, Clone, Copy)]
enum Handler {
    Document,
    Healthz,
    ListPresets,
    GetSettings,
    ResetSettings,
    AddProvider,
    UpdateProvider,
    RemoveProvider,
    ProviderModels,
    ListModels,
    AssignTask,
    TestConnection,
    GetSystem,
    GetSetup,
    StartSetup,
    CancelSetup,
    LocalModels,
    DownloadLocalModel,
    CancelLocalDownload,
    UninstallLocalModel,
    GetLearner,
    SaveLearner,
    LibraryTree,
    GetLibraryFile,
    PutLibraryFile,
    MakeFolder,
    MoveEntry,
    DeleteEntry,
    SearchLibrary,
    Dashboard,
    CheckAnswers,
    GetNotebook,
    SaveNotebook,
    RequestMaterial,
    DismissRequest,
    ListFolders,
    GetSpeechSettings,
    SaveSpeechSettings,
    SpeechModels,
    DownloadModel,
    CancelDownload,
    UninstallModel,
    Voices,
    PreviewVoice,
    SpeechStatus,
    CheckSpeech,
    HearSpeech,
}

impl Handler {
    /// Mounted only with the local-mode routes.
    const fn local(self) -> bool {
        matches!(
            self,
            Self::GetSystem
                | Self::GetSetup
                | Self::StartSetup
                | Self::CancelSetup
                | Self::LocalModels
                | Self::DownloadLocalModel
                | Self::CancelLocalDownload
                | Self::UninstallLocalModel
        )
    }
}

/// Every route, in the order the Python app registered them (`/openapi.json` first, then the
/// health, LLM, local-mode (when mounted), learner, library, notebook and speech routers), with
/// its methods: the first route whose path matches names the methods of a 405. The document is a plain Starlette route, which answers HEAD with GET;
/// `FastAPI`'s own routes answer only their method.
const TABLE: [(&[Method], &str, Handler); 47] = [
    (
        &[Method::GET, Method::HEAD],
        "/openapi.json",
        Handler::Document,
    ),
    (&[Method::GET], "/healthz", Handler::Healthz),
    (&[Method::GET], "/v1/llm/presets", Handler::ListPresets),
    (&[Method::GET], "/v1/llm/settings", Handler::GetSettings),
    (
        &[Method::DELETE],
        "/v1/llm/settings",
        Handler::ResetSettings,
    ),
    (&[Method::POST], "/v1/llm/providers", Handler::AddProvider),
    (
        &[Method::PUT],
        "/v1/llm/providers/{provider_id}",
        Handler::UpdateProvider,
    ),
    (
        &[Method::DELETE],
        "/v1/llm/providers/{provider_id}",
        Handler::RemoveProvider,
    ),
    (
        &[Method::GET],
        "/v1/llm/providers/{provider_id}/models",
        Handler::ProviderModels,
    ),
    (&[Method::POST], "/v1/llm/models", Handler::ListModels),
    (&[Method::PUT], "/v1/llm/tasks/{task}", Handler::AssignTask),
    (&[Method::POST], "/v1/llm/test", Handler::TestConnection),
    (&[Method::GET], "/v1/system", Handler::GetSystem),
    (&[Method::GET], "/v1/setup", Handler::GetSetup),
    (&[Method::POST], "/v1/setup", Handler::StartSetup),
    (&[Method::DELETE], "/v1/setup", Handler::CancelSetup),
    (&[Method::GET], "/v1/llm/local-models", Handler::LocalModels),
    (
        &[Method::POST],
        "/v1/llm/local-models/{key}/download",
        Handler::DownloadLocalModel,
    ),
    (
        &[Method::DELETE],
        "/v1/llm/local-models/{key}/download",
        Handler::CancelLocalDownload,
    ),
    (
        &[Method::DELETE],
        "/v1/llm/local-models/{key}",
        Handler::UninstallLocalModel,
    ),
    (&[Method::GET], "/v1/learner", Handler::GetLearner),
    (&[Method::PUT], "/v1/learner", Handler::SaveLearner),
    (&[Method::GET], "/v1/library/tree", Handler::LibraryTree),
    (&[Method::GET], "/v1/library/file", Handler::GetLibraryFile),
    (&[Method::PUT], "/v1/library/file", Handler::PutLibraryFile),
    (&[Method::POST], "/v1/library/folders", Handler::MakeFolder),
    (&[Method::POST], "/v1/library/move", Handler::MoveEntry),
    (
        &[Method::DELETE],
        "/v1/library/entries",
        Handler::DeleteEntry,
    ),
    (&[Method::GET], "/v1/library/search", Handler::SearchLibrary),
    (&[Method::GET], "/v1/library/dashboard", Handler::Dashboard),
    (&[Method::POST], "/v1/library/check", Handler::CheckAnswers),
    (&[Method::GET], "/v1/notebook", Handler::GetNotebook),
    (&[Method::PUT], "/v1/notebook", Handler::SaveNotebook),
    (
        &[Method::POST],
        "/v1/notebook/requests",
        Handler::RequestMaterial,
    ),
    (
        &[Method::DELETE],
        "/v1/notebook/requests/{request_id}",
        Handler::DismissRequest,
    ),
    (&[Method::GET], "/v1/notebook/folders", Handler::ListFolders),
    (
        &[Method::GET],
        "/v1/speech/settings",
        Handler::GetSpeechSettings,
    ),
    (
        &[Method::PUT],
        "/v1/speech/settings",
        Handler::SaveSpeechSettings,
    ),
    (&[Method::GET], "/v1/speech/models", Handler::SpeechModels),
    (
        &[Method::POST],
        "/v1/speech/models/{key}/download",
        Handler::DownloadModel,
    ),
    (
        &[Method::DELETE],
        "/v1/speech/models/{key}/download",
        Handler::CancelDownload,
    ),
    (
        &[Method::DELETE],
        "/v1/speech/models/{key}",
        Handler::UninstallModel,
    ),
    (&[Method::GET], "/v1/speech/voices", Handler::Voices),
    (&[Method::POST], "/v1/speech/preview", Handler::PreviewVoice),
    (&[Method::GET], "/v1/speech/status", Handler::SpeechStatus),
    (&[Method::POST], "/v1/speech/check", Handler::CheckSpeech),
    (&[Method::POST], "/v1/speech/heard", Handler::HearSpeech),
];

struct AppState {
    container: Arc<Container>,
    /// The local-mode routes are mounted.
    local_routes: bool,
    /// The served `OpenAPI` document, as JSON bytes.
    document: Vec<u8>,
    cors: Cors,
    /// Local mode: only the loopback names are answered.
    trusted_hosts: bool,
    ui_dir: Option<PathBuf>,
    /// `VT_CORS_ORIGINS`: the origins that may open a conversation's socket.
    cors_origins: Vec<String>,
    conversations: Arc<Conversations>,
    /// `VT_API_TOKEN`: every request must carry it (the api inside the phone app).
    token: Option<Secret>,
}

/// The router the server serves. `local_routes`: mount the local-mode routes (`None`: in local
/// mode only); the served `OpenAPI` document follows it. Unknown paths answer 404
/// `{"detail":"Not Found"}`, a known path with another method 405 `{"detail":"Method Not
/// Allowed"}`, and a path that matches only with or without a trailing slash a 307 redirect, as
/// Starlette does.
pub fn router(
    settings: &Settings,
    container: Arc<Container>,
    local_routes: Option<bool>,
) -> axum::Router {
    router_with(
        settings,
        container,
        local_routes,
        Arc::new(Conversations::default()),
    )
}

/// [`router`], its conversations tracked in `conversations` (the server's shutdown closes them).
pub(crate) fn router_with(
    settings: &Settings,
    container: Arc<Container>,
    local_routes: Option<bool>,
    conversations: Arc<Conversations>,
) -> axum::Router {
    let local_routes = local_routes.unwrap_or_else(|| settings.local());
    let state = AppState {
        container,
        local_routes,
        document: serde_json::to_vec(&openapi::document(local_routes)).unwrap_or_default(),
        cors: Cors::new(&settings.cors_origins, settings.api_token.is_some()),
        trusted_hosts: settings.local(),
        ui_dir: settings.ui_dir.clone(),
        cors_origins: settings.cors_origins.clone(),
        conversations,
        token: settings.api_token.clone(),
    };
    axum::Router::new()
        .fallback(dispatch)
        .with_state(Arc::new(state))
}

/// The middleware, outermost first: the trusted hosts, CORS, then the routes; a 500 is answered
/// bare, as Starlette's outermost error middleware answered it.
async fn dispatch(State(state): State<Arc<AppState>>, request: Request) -> Response {
    // uvicorn's parser refused a request target with a byte past ASCII before the app saw it.
    if !request
        .uri()
        .path_and_query()
        .is_none_or(|target| target.as_str().is_ascii())
    {
        return invalid_request();
    }
    // websockets judged a handshake before the app saw it.
    if ws::is_upgrade(request.headers())
        && let Some(refused) = ws::handshake_refused(request.method(), request.headers())
    {
        return refused;
    }
    if state.trusted_hosts {
        let host = request
            .headers()
            .get(HOST)
            .and_then(|value| value.to_str().ok());
        if !hosts::trusted(host) {
            let mut refused = text_response(StatusCode::BAD_REQUEST, "Invalid host header");
            if ws::is_upgrade(request.headers()) {
                // uvicorn closed a WebSocket's connection after an HTTP answer.
                refused
                    .headers_mut()
                    .insert(CONNECTION, HeaderValue::from_static("close"));
            }
            return refused;
        }
    }
    if let Some(expected) = &state.token
        && let Some(refused) = without_token(&state.cors, expected, &request)
    {
        return refused;
    }
    // CORS does not apply to WebSockets: the conversation checks the origin itself.
    if ws::is_upgrade(request.headers()) {
        let path = unquote(request.uri().path());
        return ws::upgrade(
            Arc::clone(&state.container),
            &state.cors_origins,
            Arc::clone(&state.conversations),
            &path,
            request,
        )
        .await;
    }
    if let Some(preflight) = state.cors.preflight(request.method(), request.headers()) {
        return preflight;
    }
    let headers = request.headers().clone();
    let mut response = AssertUnwindSafe(route(&state, request))
        .catch_unwind()
        .await
        .unwrap_or_else(|_| ApiError::Internal.into_response());
    if response.extensions().get::<Unhandled>().is_none() {
        state.cors.decorate(&headers, &mut response);
    }
    response
}

/// The 401 for a request without the per-launch token. A CORS preflight needs none: the browser
/// sends it without credentials, and it only asks which headers the real request may carry. It is
/// a preflight only as `Cors::preflight` counts one (`OPTIONS` with an `Origin` and an
/// `Access-Control-Request-Method`), so nothing else reaches the routes without the token.
fn without_token(cors: &Cors, expected: &Secret, request: &Request) -> Option<Response> {
    let headers = request.headers();
    let websocket = ws::is_upgrade(headers);
    let preflight = !websocket
        && request.method() == Method::OPTIONS
        && headers.contains_key(http::header::ORIGIN)
        && headers.contains_key("access-control-request-method");
    if preflight || token::allowed(expected, headers, request.uri().query(), websocket) {
        return None;
    }
    let mut refused = token::refused();
    if websocket {
        // uvicorn closed a WebSocket's connection after an HTTP answer.
        refused
            .headers_mut()
            .insert(CONNECTION, HeaderValue::from_static("close"));
    } else {
        // The UI reads the 401 itself, so the browser must let it see the answer.
        cors.decorate(headers, &mut refused);
    }
    Some(refused)
}

impl AppState {
    /// The routes this app serves, in order.
    fn routes(&self) -> impl Iterator<Item = &'static (&'static [Method], &'static str, Handler)> {
        TABLE
            .iter()
            .filter(|(_, _, handler)| self.local_routes || !handler.local())
    }
}

/// uvicorn's answer to a request its parser refused: a 400 with its text, the connection
/// closed, logged as a warning with no access line, and no CORS headers.
fn invalid_request() -> Response {
    const MESSAGE: &str = "Invalid HTTP request received.";
    tracing::warn!("{MESSAGE}");
    let mut response = text_response(StatusCode::BAD_REQUEST, MESSAGE);
    response
        .headers_mut()
        .insert(CONNECTION, HeaderValue::from_static("close"));
    response.extensions_mut().insert(ws::Unlogged);
    response
}

/// The path parameters of `path` under `template` (`{name}` matches one non-empty segment).
fn matches(template: &'static str, path: &str) -> Option<PathParams> {
    let wanted: Vec<&'static str> = template.split('/').collect();
    let given: Vec<&str> = path.split('/').collect();
    if wanted.len() != given.len() {
        return None;
    }
    let mut params = Vec::new();
    for (segment, value) in wanted.into_iter().zip(given) {
        let name = segment
            .strip_prefix('{')
            .and_then(|name| name.strip_suffix('}'));
        match name {
            Some(name) if !value.is_empty() => params.push((name, value.to_owned())),
            None if segment == value => {}
            _ => return None,
        }
    }
    Some(PathParams(params))
}

async fn route(state: &AppState, mut request: Request) -> Response {
    let method = request.method().clone();
    let path = unquote(request.uri().path());
    let host = request
        .headers()
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let query = request.uri().query().map(str::to_owned);

    let mut partial: Option<&[Method]> = None;
    for (route_methods, template, handler) in state.routes() {
        if let Some(params) = matches(template, &path) {
            if route_methods.contains(&method) {
                request.extensions_mut().insert(params.clone());
                return call(*handler, state, params, request).await;
            }
            partial.get_or_insert(route_methods);
        }
    }
    if let Some(folder) = &state.ui_dir {
        return static_ui::serve(folder.clone(), &method, path, |slashed| {
            redirect(host.as_deref(), &slashed, query.as_deref())
        })
        .await;
    }
    if let Some(allowed) = partial {
        let mut response = ApiError::Detail(
            StatusCode::METHOD_NOT_ALLOWED,
            "Method Not Allowed".to_owned(),
        )
        .into_response();
        let names: Vec<&str> = allowed.iter().map(Method::as_str).collect();
        if let Ok(value) = HeaderValue::from_str(&names.join(", ")) {
            response.headers_mut().insert(ALLOW, value);
        }
        return response;
    }
    if path != "/" {
        let other = if path.ends_with('/') {
            path.trim_end_matches('/').to_owned()
        } else {
            format!("{path}/")
        };
        if state
            .routes()
            .any(|(_, template, _)| matches(template, &other).is_some())
        {
            return redirect(host.as_deref(), &other, query.as_deref());
        }
    }
    ApiError::Detail(StatusCode::NOT_FOUND, "Not Found".to_owned()).into_response()
}

async fn call(
    handler: Handler,
    state: &AppState,
    params: PathParams,
    request: Request,
) -> Response {
    let container = &state.container;
    match handler {
        Handler::Document => {
            let mut response = (StatusCode::OK, state.document.clone()).into_response();
            response
                .headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            response
        }
        Handler::Healthz => health::healthz(),
        Handler::ListPresets => llm::list_presets(),
        Handler::GetSettings => llm::get_settings(container).await,
        Handler::ResetSettings => llm::reset_settings(container).await,
        Handler::AddProvider => llm::add_provider(container, request).await,
        Handler::UpdateProvider => llm::update_provider(container, &params, request).await,
        Handler::RemoveProvider => llm::remove_provider(container, &params).await,
        Handler::ProviderModels => llm::provider_models(container, &params).await,
        Handler::ListModels => llm::list_models(container, request).await,
        Handler::AssignTask => llm::assign_task(container, &params, request).await,
        Handler::TestConnection => llm::test_connection(container, request).await,
        Handler::GetSystem => local::get_system(container).await.into_response(),
        Handler::GetSetup => local::get_setup(container).await.into_response(),
        Handler::StartSetup => local::start_setup(container, request).await.into_response(),
        Handler::CancelSetup => local::cancel_setup(container).await.into_response(),
        Handler::LocalModels => local::get_local_models(container).await.into_response(),
        Handler::DownloadLocalModel => local::download_local_model(container, &params)
            .await
            .into_response(),
        Handler::CancelLocalDownload => local::cancel_local_model_download(container, &params)
            .await
            .into_response(),
        Handler::UninstallLocalModel => local::uninstall_local_model(container, &params)
            .await
            .into_response(),
        Handler::GetLearner => learner::get_learner(container).await,
        Handler::SaveLearner => learner::save_learner(container, request).await,
        Handler::LibraryTree => library::get_tree(container).await,
        Handler::GetLibraryFile => library::get_file(container, request.uri().query()).await,
        Handler::PutLibraryFile => library::put_file(container, request).await,
        Handler::MakeFolder => library::post_folder(container, request).await,
        Handler::MoveEntry => library::post_move(container, request).await,
        Handler::DeleteEntry => library::delete_entry(container, request.uri().query()).await,
        Handler::SearchLibrary => library::get_search(container, request.uri().query()).await,
        Handler::Dashboard => library::get_dashboard(container).await,
        Handler::CheckAnswers => library::post_check(container, request).await,
        Handler::GetNotebook => notebook::get_notebook(container).await,
        Handler::SaveNotebook => notebook::save_notebook(container, request).await,
        Handler::RequestMaterial => notebook::request_material(container, request).await,
        Handler::DismissRequest => notebook::dismiss_request(container, &params).await,
        Handler::ListFolders => notebook::list_folders(container, request.uri().query()).await,
        Handler::GetSpeechSettings => speech::get_settings(container).await,
        Handler::SaveSpeechSettings => speech::save_settings(container, request).await,
        Handler::SpeechModels => speech::get_models(container).await,
        Handler::DownloadModel => speech::download_model(container, &params, request).await,
        Handler::CancelDownload => speech::cancel_download(container, &params).await,
        Handler::UninstallModel => speech::uninstall_model(container, &params).await,
        Handler::Voices => speech::get_voices(container, request.uri().query()).await,
        Handler::PreviewVoice => speech::preview_voice(container, request).await,
        Handler::SpeechStatus => speech::speech_status(container).await,
        Handler::CheckSpeech => {
            speech::check_speech(container, state.conversations.any_open()).await
        }
        Handler::HearSpeech => {
            speech::hear_speech(container, state.conversations.any_open(), request).await
        }
    }
}

/// A 307 to `path` (decoded) on the request's host, the query kept, quoted as Starlette's
/// `RedirectResponse` quotes a URL. Without a `Host` header the URL is the bare path, which the
/// client resolves against the address it used (Starlette wrote the server's own address).
fn redirect(host: Option<&str>, path: &str, query: Option<&str>) -> Response {
    let mut url = host.map_or_else(|| path.to_owned(), |host| format!("http://{host}{path}"));
    if let Some(query) = query.filter(|query| !query.is_empty()) {
        url.push('?');
        url.push_str(query);
    }
    let mut quoted = String::with_capacity(url.len());
    for byte in url.bytes() {
        if byte.is_ascii_alphanumeric() || b"_.-~:/%#?=@[]!$&'()*+,;".contains(&byte) {
            quoted.push(char::from(byte));
        } else {
            let _ = write!(quoted, "%{byte:02X}");
        }
    }
    match HeaderValue::from_str(&quoted) {
        Ok(location) => (StatusCode::TEMPORARY_REDIRECT, [(LOCATION, location)]).into_response(),
        Err(_) => ApiError::Detail(StatusCode::NOT_FOUND, "Not Found".to_owned()).into_response(),
    }
}

/// The path as the ASGI server decoded it: `%XX` decoded, the bytes read as UTF-8 (bad ones as
/// U+FFFD).
fn unquote(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escape = (bytes[index] == b'%')
            .then(|| bytes.get(index + 1..index + 3))
            .flatten()
            .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(byte) = escape {
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}
