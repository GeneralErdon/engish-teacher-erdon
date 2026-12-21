//! Starlette's `CORSMiddleware`: the configured origins, methods `GET POST PUT PATCH DELETE`,
//! the header `Content-Type` (and `Authorization` when the api has a per-launch token). A preflight
//! answers 200 `OK`; one with a disallowed origin, method or header answers 400 with Starlette's
//! text. Every other answer says `Vary: Origin`.

use axum::response::Response;
use http::header::{ACCESS_CONTROL_ALLOW_ORIGIN, VARY};
use http::{HeaderMap, HeaderValue, Method, StatusCode};

use super::errors::text_response;

const ALLOW_METHODS: [&str; 5] = ["GET", "POST", "PUT", "PATCH", "DELETE"];

/// The CORS-safelisted headers and `Content-Type`, sorted as Starlette lists them.
const ALLOW_HEADERS: [&str; 4] = [
    "Accept",
    "Accept-Language",
    "Content-Language",
    "Content-Type",
];

const PREFLIGHT_VARY: &str = "Origin, Access-Control-Request-Method, Access-Control-Request-Headers, \
                              Access-Control-Request-Private-Network";

/// The origins allowed (`VT_CORS_ORIGINS`); `*` allows any.
#[derive(Debug, Clone)]
pub(crate) struct Cors {
    origins: Vec<String>,
    any_origin: bool,
    /// The request headers a preflight may ask for.
    headers: Vec<&'static str>,
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

impl Cors {
    /// `authorization`: the api has a per-launch token, which the UI sends in that header.
    pub(crate) fn new(origins: &[String], authorization: bool) -> Self {
        let mut headers = ALLOW_HEADERS.to_vec();
        if authorization {
            headers.push("Authorization");
            headers.sort_unstable();
        }
        Self {
            any_origin: origins.iter().any(|origin| origin == "*"),
            origins: origins.to_vec(),
            headers,
        }
    }

    fn allowed(&self, origin: &str) -> bool {
        self.any_origin || self.origins.iter().any(|allowed| allowed == origin)
    }

    /// A preflight's answer, when the request is one: `OPTIONS` with an `Origin` and an
    /// `Access-Control-Request-Method`.
    pub(crate) fn preflight(&self, method: &Method, headers: &HeaderMap) -> Option<Response> {
        if method != Method::OPTIONS {
            return None;
        }
        let origin = header(headers, "origin")?;
        let requested_method = header(headers, "access-control-request-method")?;
        let mut answer = vec![("vary", PREFLIGHT_VARY.to_owned())];
        if self.any_origin {
            answer.push(("access-control-allow-origin", "*".to_owned()));
        }
        answer.push(("access-control-allow-methods", ALLOW_METHODS.join(", ")));
        answer.push(("access-control-max-age", "600".to_owned()));
        answer.push(("access-control-allow-headers", self.headers.join(", ")));
        let mut failures = Vec::new();
        if self.allowed(origin) {
            if !self.any_origin {
                answer.push(("access-control-allow-origin", origin.to_owned()));
            }
        } else {
            failures.push("origin");
        }
        if !ALLOW_METHODS.contains(&requested_method) {
            failures.push("method");
        }
        if let Some(requested) = header(headers, "access-control-request-headers") {
            let allowed: Vec<String> = self
                .headers
                .iter()
                .map(|name| name.to_ascii_lowercase())
                .collect();
            let refused = requested
                .to_lowercase()
                .split(',')
                .any(|name| !allowed.iter().any(|allowed| allowed == name.trim()));
            if refused {
                failures.push("headers");
            }
        }
        if headers.contains_key("access-control-request-private-network") {
            failures.push("private-network");
        }
        let mut response = if failures.is_empty() {
            text_response(StatusCode::OK, "OK")
        } else {
            let text = format!("Disallowed CORS {}", failures.join(", "));
            let mut response = text_response(StatusCode::BAD_REQUEST, "");
            *response.body_mut() = axum::body::Body::from(text);
            response
        };
        for (name, value) in answer {
            if let Ok(value) = HeaderValue::from_str(&value) {
                response.headers_mut().insert(name, value);
            }
        }
        Some(response)
    }

    /// Any other answer: `Access-Control-Allow-Origin` for an allowed origin (`*` when any is),
    /// and `Origin` added to `Vary`.
    pub(crate) fn decorate(&self, request: &HeaderMap, response: &mut Response) {
        let headers = response.headers_mut();
        if let Some(origin) = header(request, "origin") {
            if self.any_origin {
                headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
            } else if self.allowed(origin)
                && let Ok(value) = HeaderValue::from_str(origin)
            {
                headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, value);
            }
        }
        let mut vary: Vec<String> = headers
            .get_all(VARY)
            .iter()
            .filter_map(|value| value.to_str().ok().map(str::to_owned))
            .collect();
        vary.push("Origin".to_owned());
        if let Ok(value) = HeaderValue::from_str(&vary.join(", ")) {
            headers.insert(VARY, value);
        }
    }
}
