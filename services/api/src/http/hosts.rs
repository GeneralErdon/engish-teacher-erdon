//! Local mode only: Starlette's `TrustedHostMiddleware` with `127.0.0.1` and `localhost` (any
//! port). Any other `Host` answers 400 `Invalid host header`.

/// The `Host` names the api answers in local mode.
const LOOPBACK_NAMES: [&str; 2] = ["127.0.0.1", "localhost"];

/// `host[:port]` naming this computer: the name in any case, the port digits only.
pub(crate) fn trusted(host: Option<&str>) -> bool {
    let Some(host) = host else {
        return false;
    };
    let (name, port) = match host.split_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (host, None),
    };
    let port_ok =
        port.is_none_or(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()));
    port_ok
        && LOOPBACK_NAMES
            .iter()
            .any(|loopback| name.eq_ignore_ascii_case(loopback))
}
