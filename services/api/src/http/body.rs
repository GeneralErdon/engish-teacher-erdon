//! Request extractors that refuse as `FastAPI` does: a JSON body read by [`FromJson`] (problems at
//! `["body", …]`), and a path segment that must be one of a literal's values.

use axum::extract::{FromRequest, FromRequestParts, RawPathParams, Request};
use http::StatusCode;
use http::header::CONTENT_TYPE;
use http::request::Parts;
use vt_contracts::validate::{FromJson, Issue, Literal, Loc, literal_issue};

use super::errors::ApiError;
use crate::adapters::python_json::{self, Failure, PyValue};

/// The names of the routes' path parameters.
const PARAM_NAMES: [&str; 4] = ["provider_id", "task", "key", "request_id"];

/// The path parameters the router matched, by name, in the template's order.
#[derive(Debug, Clone, Default)]
pub(crate) struct PathParams(pub(crate) Vec<(&'static str, String)>);

/// A request body before validation, as `FastAPI` hands it to pydantic.
pub(crate) enum BodyInput {
    /// No bytes at all.
    Missing,
    /// Parsed JSON (the content type said JSON).
    Json(Parsed),
    /// Bytes not sent as JSON: pydantic sees bytes, not an object.
    NotJson,
}

/// A JSON body as the validators read it, and what in it pydantic cannot read: strings holding
/// a lone surrogate (`"\ud800"`).
pub(crate) struct Parsed {
    value: serde_json::Value,
    /// Where a field's string holds one. The validators see `{}` there, which every string
    /// reader refuses at that place; the refusal becomes `string_unicode`.
    unreadable: Vec<Vec<Loc>>,
    /// A key of the body's object holds one: pydantic, looking for unknown fields, stops there.
    unreadable_key: bool,
}

/// The fields whose strings pydantic hands to Python code without reading them first (the API
/// key's own check), which sees a lone surrogate as any character outside printable ASCII:
/// U+FFFD stands for it.
const READ_BY_PYTHON: [&str; 1] = ["api_key"];

/// `application/json` or `application/<anything>+json`, in any case, with any parameters, as
/// `email.message` reads the header.
fn is_json(content_type: &str) -> bool {
    let media = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match media.split_once('/') {
        Some(("application", subtype)) if !subtype.contains('/') => {
            subtype == "json" || subtype.ends_with("+json")
        }
        _ => false,
    }
}

fn unparsable() -> ApiError {
    ApiError::Detail(
        StatusCode::BAD_REQUEST,
        "There was an error parsing the body".to_owned(),
    )
}

/// The body as `FastAPI` reads it: JSON only when the content type says so; broken JSON is a
/// 422 `json_invalid` at Python's character offset; bytes that cannot be decoded (or JSON nested
/// past Python's limits) are a 400.
pub(crate) async fn read_body(request: Request) -> Result<BodyInput, ApiError> {
    let json = request
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(is_json);
    let bytes = axum::body::to_bytes(request.into_body(), usize::MAX)
        .await
        .map_err(|_| unparsable())?;
    if bytes.is_empty() {
        return Ok(BodyInput::Missing);
    }
    if !json {
        return Ok(BodyInput::NotJson);
    }
    let text = decode(&bytes).ok_or_else(unparsable)?;
    match python_json::parse(&text) {
        Ok(value) => {
            let unreadable_key = matches!(&value, PyValue::Dict(entries)
                if entries.iter().any(|(key, _)| lone_surrogate(key)));
            let mut unreadable = Vec::new();
            let value = for_validators(&value, &mut Vec::new(), &mut unreadable);
            Ok(BodyInput::Json(Parsed {
                value,
                unreadable,
                unreadable_key,
            }))
        }
        Err(Failure::At { at: offset, .. }) => Err(ApiError::Validation(vec![Issue::new(
            vec![Loc::from("body"), Loc::Index(offset)],
            "json_invalid",
            "JSON decode error",
        )])),
        Err(Failure::Other) => Err(unparsable()),
    }
}

/// The bytes' text as `json.loads` decodes bytes: in the encoding a byte-order mark names, else
/// in the one the zero bytes of the first characters tell (`json.detect_encoding`), else UTF-8.
/// Bytes that are not text in that encoding, a surrogate encoded on its own among them, are
/// `None`.
fn decode(bytes: &[u8]) -> Option<String> {
    #[derive(Clone, Copy)]
    enum Order {
        Big,
        Little,
    }
    fn utf16(bytes: &[u8], order: Order) -> Option<String> {
        let (pairs, []) = bytes.as_chunks::<2>() else {
            return None;
        };
        let units = pairs.iter().map(|&pair| match order {
            Order::Big => u16::from_be_bytes(pair),
            Order::Little => u16::from_le_bytes(pair),
        });
        char::decode_utf16(units)
            .collect::<Result<String, _>>()
            .ok()
    }
    fn utf32(bytes: &[u8], order: Order) -> Option<String> {
        let (quads, []) = bytes.as_chunks::<4>() else {
            return None;
        };
        quads
            .iter()
            .map(|&quad| {
                char::from_u32(match order {
                    Order::Big => u32::from_be_bytes(quad),
                    Order::Little => u32::from_le_bytes(quad),
                })
            })
            .collect()
    }

    if let Some(rest) = bytes.strip_prefix(b"\x00\x00\xfe\xff") {
        return utf32(rest, Order::Big);
    }
    if let Some(rest) = bytes.strip_prefix(b"\xff\xfe\x00\x00") {
        return utf32(rest, Order::Little);
    }
    if let Some(rest) = bytes.strip_prefix(b"\xfe\xff") {
        return utf16(rest, Order::Big);
    }
    if let Some(rest) = bytes.strip_prefix(b"\xff\xfe") {
        return utf16(rest, Order::Little);
    }
    if let Some(rest) = bytes.strip_prefix(b"\xef\xbb\xbf") {
        return String::from_utf8(rest.to_vec()).ok();
    }
    match *bytes {
        [0, second, _, _, ..] if second != 0 => utf16(bytes, Order::Big),
        [0, _, _, _, ..] => utf32(bytes, Order::Big),
        [_, 0, third, fourth, ..] if third != 0 || fourth != 0 => utf16(bytes, Order::Little),
        [_, 0, _, _, ..] => utf32(bytes, Order::Little),
        [0, _] => utf16(bytes, Order::Big),
        [_, 0] => utf16(bytes, Order::Little),
        _ => String::from_utf8(bytes.to_vec()).ok(),
    }
}

fn lone_surrogate(points: &[u32]) -> bool {
    points.iter().any(|point| (0xD800..=0xDFFF).contains(point))
}

/// The value as the validators read it, noting in `unreadable` where a string below the top
/// level holds a lone surrogate (it becomes `{}`), but in the fields of [`READ_BY_PYTHON`]. At
/// the top level such a string is any string: not an object.
fn for_validators(
    value: &PyValue,
    loc: &mut Vec<Loc>,
    unreadable: &mut Vec<Vec<Loc>>,
) -> serde_json::Value {
    let read_by_python = matches!(loc.as_slice(),
        [Loc::Key(field)] if READ_BY_PYTHON.contains(&field.as_str()));
    match value {
        PyValue::Str(points) if !loc.is_empty() && !read_by_python && lone_surrogate(points) => {
            unreadable.push(loc.clone());
            serde_json::Value::Object(serde_json::Map::new())
        }
        PyValue::List(items) => serde_json::Value::Array(
            items
                .iter()
                .enumerate()
                .map(|(index, item)| {
                    loc.push(Loc::Index(index));
                    let item = for_validators(item, loc, unreadable);
                    loc.pop();
                    item
                })
                .collect(),
        ),
        PyValue::Dict(entries) => serde_json::Value::Object(
            entries
                .iter()
                .map(|(key, item)| {
                    let key = python_json::text_of(key);
                    loc.push(Loc::Key(key.clone()));
                    let item = for_validators(item, loc, unreadable);
                    loc.pop();
                    (key, item)
                })
                .collect(),
        ),
        other => python_json::to_serde(other),
    }
}

fn unicode_issue(loc: Vec<Loc>) -> Issue {
    Issue::new(
        loc,
        "string_unicode",
        "Input should be a valid string, unable to parse raw data as a unicode string",
    )
}

/// `T` from the body, its problems at `["body", …]`. Every body is a model that refuses unknown
/// fields: a key pydantic cannot read is the one problem it reports (it looks for unknown
/// fields after the known ones, and stops there).
pub(crate) fn validate_body<T: FromJson>(input: BodyInput) -> Result<T, Vec<Issue>> {
    let (value, unreadable) = match input {
        BodyInput::Missing => {
            return Err(vec![Issue::new(
                vec![Loc::from("body")],
                "missing",
                "Field required",
            )]);
        }
        BodyInput::Json(Parsed {
            unreadable_key: true,
            ..
        }) => return Err(vec![unicode_issue(vec![Loc::from("body")])]),
        BodyInput::Json(Parsed {
            value, unreadable, ..
        }) => (value, unreadable),
        BodyInput::NotJson => (serde_json::Value::Null, Vec::new()),
    };
    T::from_json(&value).map_err(|issues| {
        issues
            .into_iter()
            .map(|issue| {
                // A field pydantic reads finds the string unreadable; an unknown one is refused
                // whatever it holds.
                let mut issue =
                    if issue.kind != "extra_forbidden" && unreadable.contains(&issue.loc) {
                        unicode_issue(issue.loc)
                    } else {
                        issue
                    };
                issue.loc.insert(0, Loc::from("body"));
                issue
            })
            .collect()
    })
}

/// The path parameter `name` as one of `T`'s values; otherwise its problem at `["path", name]`.
pub(crate) fn path_literal<T: Literal>(params: &PathParams, name: &str) -> Result<T, Issue> {
    let value = params
        .0
        .iter()
        .find(|(param, _)| *param == name)
        .map_or("", |(_, value)| value.as_str());
    T::parse(value)
        .ok_or_else(|| literal_issue(T::VALUES, vec![Loc::from("path"), Loc::from(name)]))
}

/// A JSON body. Broken JSON is `{"type": "json_invalid", "loc": ["body", <character offset>],
/// "msg": "JSON decode error"}`; a missing body is `loc ["body"]`, `"missing"`, "Field required".
#[derive(Debug)]
pub struct Body<T>(pub T);

impl<S: Send + Sync, T: FromJson> FromRequest<S> for Body<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, _state: &S) -> Result<Self, Self::Rejection> {
        let input = read_body(request).await?;
        validate_body(input).map(Body).map_err(ApiError::Validation)
    }
}

/// A path parameter that must be one of `T`'s values; otherwise a 422 at `["path", <name>]`. The
/// parameters this app's router matched are read, else axum's (in an axum route); a route has
/// one.
#[derive(Debug)]
pub struct PathLiteral<T>(pub T);

impl<S: Send + Sync, T: Literal + Send> FromRequestParts<S> for PathLiteral<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let params = match parts.extensions.get::<PathParams>() {
            Some(params) => params.clone(),
            None => RawPathParams::from_request_parts(parts, state)
                .await
                .map(|raw| {
                    PathParams(
                        raw.iter()
                            .filter_map(|(name, value)| {
                                PARAM_NAMES
                                    .iter()
                                    .find(|known| **known == name)
                                    .map(|known| (*known, value.to_owned()))
                            })
                            .collect(),
                    )
                })
                .unwrap_or_default(),
        };
        let name = params.0.first().map_or("", |(name, _)| *name);
        path_literal(&params, name)
            .map(PathLiteral)
            .map_err(|issue| ApiError::Validation(vec![issue]))
    }
}

/// The last value of `name` in a query string, as Starlette reads one (`parse_qsl` keeping
/// blank values): `&`-separated pairs, `+` a space, `%XX` decoded as UTF-8 (bad bytes as
/// U+FFFD), and a name with no `=` an empty value. The query is ASCII: a request target with
/// any other byte was refused before routing, as uvicorn's parser refused it.
pub(crate) fn query_value(query: Option<&str>, name: &str) -> Option<String> {
    let mut found = None;
    for pair in query.unwrap_or_default().split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if form_decoded(key) == name {
            found = Some(form_decoded(value));
        }
    }
    found
}

/// [`query_value`] for a required parameter: missing, it is a 422 at `["query", <name>]`.
pub(crate) fn required_query(query: Option<&str>, name: &str) -> Result<String, ApiError> {
    query_value(query, name).ok_or_else(|| {
        ApiError::Validation(vec![Issue::new(
            vec![Loc::from("query"), Loc::from(name)],
            "missing",
            "Field required",
        )])
    })
}

/// `unquote(text.replace("+", " "))`.
fn form_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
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
            decoded.push(if bytes[index] == b'+' {
                b' '
            } else {
                bytes[index]
            });
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}
