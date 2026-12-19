// Copyright (c) 2023-present Plane Software, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! `GET /api/unsplash/` — `plane.app.views.external.base.UnsplashEndpoint`
//! (`apps/api/plane/app/views/external/base.py:215-243`).
//!
//! The view has two branches, and the second one is a live call to
//! `api.unsplash.com`:
//!
//! 1. **No access key** (no `UNSPLASH_ACCESS_KEY` in the instance
//!    configuration, or an empty one — the default seed): `Response([], 200)`,
//!    body `[]`. This is what the fixture's instance configuration produces
//!    (`value = ""`, `is_encrypted = true`), and therefore what the
//!    differential scenario compares.
//! 2. **A key**: `requests.get(url, params=params, headers={"Content-Type":
//!    "application/json"}, allow_redirects=False, timeout=10)`, then
//!    `Response(resp.json(), status=resp.status_code)` — Unsplash's own JSON
//!    re-rendered by DRF, with Unsplash's status. `params` are urlencoded in
//!    insertion order (`client_id`, `page`, `per_page`, then `query` when
//!    truthy) so caller values cannot add or override parameters. A
//!    `RequestException`/`ValueError` answers 502
//!    `{"error": "Could not reach Unsplash"}` (`external/base.py:234-246`).
//!    The call site is the `UNSPLASH` preset of `crates/plane-net`
//!    (DECISIONS.md D9): environment proxies, no SSRF pinning (the host is a
//!    constant), `python-requests/2.33.0`, gzip/deflate, `Accept: */*` and
//!    the call site's `Content-Type` header on a GET.
//!
//! ## Where the key comes from
//!
//! `get_configuration_value` (`plane/license/utils/instance_value.py:17-39`)
//! reads the database whenever `SKIP_ENV_VAR` is on (the default), and the
//! environment otherwise. An encrypted row is decrypted with the Fernet scheme
//! of `plane/license/utils/encryption.py`; a decryption failure degrades to
//! `""` (and therefore to the keyless branch), exactly as the Python's
//! `except Exception: return ""` does. The key derivation and the token layout
//! are pinned by `ENV.md` §3.5, the test vector in
//! `tools/inventory/encryption_vector.py`, and [`crate::common::fernet`], which
//! owns the implementation now that more than one domain reads instance
//! configuration.

use std::sync::OnceLock;

use http::Method;
use plane_core::error::APPLICATION_JSON;
use plane_drf::error::ViewError;
use plane_drf::registry::{Registry, RegistryError};
use plane_drf::view::{BoxFuture, ViewCtx, ViewResponse};
use plane_net::{HttpEngine, OutboundRequest, SsrfPolicy, preset};
use plane_serde::Dialect;

/// `api.unsplash.com`, the host both branches build from
/// (`external/base.py:234-238`).
const BASE_URL: &str = "https://api.unsplash.com";

/// `settings.SKIP_ENV_VAR` is on by default (`plane/settings/common.py:401`), so
/// the instance configuration is the source unless a deployment turns it off.
const KEY_NAME: &str = "UNSPLASH_ACCESS_KEY";

/// Register the endpoint's `GET`.
pub fn register(registry: &mut Registry) -> Result<(), RegistryError> {
    registry
        .api_view("plane.app.views.external.base.UnsplashEndpoint")?
        .method(Method::GET, get)?;
    Ok(())
}

/// `UnsplashEndpoint.get` (`external/base.py:216-243`).
fn get<'a>(ctx: &'a ViewCtx<'a>) -> BoxFuture<'a, Result<ViewResponse, ViewError>> {
    Box::pin(async move {
        let Some(access_key) = access_key(ctx).await? else {
            // `Response([], status=200)` — DRF renders an empty list as `[]`.
            return Ok(ViewResponse::raw(200, APPLICATION_JSON, b"[]".to_vec()));
        };
        fetch(
            BASE_URL,
            &access_key,
            ctx.query().get("query"),
            ctx.query().get_or("page", "1"),
            ctx.query().get_or("per_page", "20"),
        )
        .await
    })
}

/// `requests.get(…)` + `Response(resp.json(), status=resp.status_code)`.
///
/// `base` is a parameter instead of the constant so the keyed branch can be
/// exercised against a local stub; the handler always passes [`BASE_URL`].
async fn fetch(
    base: &str,
    access_key: &str,
    query: Option<&str>,
    page: &str,
    per_page: &str,
) -> Result<ViewResponse, ViewError> {
    let url = request_url(base, access_key, query, page, per_page);

    // `requests.get(..., allow_redirects=False, timeout=10)`: environment
    // proxies, redirects off, 10 s socket timeout, no SSRF pinning.
    let (response, _) = match engine()
        .fetch(
            &preset::UNSPLASH,
            Method::GET,
            &SsrfPolicy::strict(),
            &url,
            &OutboundRequest::new(),
        )
        .await
    {
        Ok(response) => response,
        Err(error) if error.is_value_error() || error.is_request_exception() => {
            return Ok(unreachable());
        }
        Err(error) => {
            return Err(ViewError::Unknown(format!(
                "the Unsplash request failed: {error}"
            )));
        }
    };

    // `resp.json()` is `json.loads(resp.text)`: a decode error is a `ValueError`
    // caught by the endpoint and answered as 502. A successful body is
    // re-rendered by DRF's `JSONRenderer`.
    let text = response.text();
    if text.trim() == "null" {
        // `Response(None)` renders an empty body (`JSONRenderer.render`).
        return Ok(ViewResponse::raw(
            response.status,
            APPLICATION_JSON,
            Vec::new(),
        ));
    }
    let mut body = Vec::with_capacity(text.len());
    if plane_serde::transcode_json(Dialect::Drf, &text, &mut body).is_err() {
        return Ok(unreachable());
    }
    Ok(ViewResponse::raw(response.status, APPLICATION_JSON, body))
}

/// `Response({"error": "Could not reach Unsplash"}, status=502)`
/// (`external/base.py:245-246`).
fn unreachable() -> ViewResponse {
    ViewResponse::raw(
        502,
        APPLICATION_JSON,
        br#"{"error":"Could not reach Unsplash"}"#.to_vec(),
    )
}

/// The Unsplash URL for `params = {"client_id": …, "page": …, "per_page": …}`
/// plus `"query"` when the query string is truthy, urlencoded the way
/// `requests` does (`requests/models.py:_encode_params` ->
/// `urllib.parse.urlencode`, i.e. `quote_plus` with `safe=""`).
///
/// `base` is a parameter instead of the constant so the keyed branch can be
/// exercised against a local stub; the handler always passes [`BASE_URL`].
fn request_url(
    base: &str,
    access_key: &str,
    query: Option<&str>,
    page: &str,
    per_page: &str,
) -> String {
    let search = query.is_some_and(|query| !query.is_empty());
    let path = if search {
        "/search/photos/"
    } else {
        "/photos/"
    };
    let mut params: Vec<(&str, &str)> = vec![
        ("client_id", access_key),
        ("page", page),
        ("per_page", per_page),
    ];
    if let Some(query) = query.filter(|query| !query.is_empty()) {
        params.push(("query", query));
    }
    let encoded = params
        .into_iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                urlencode_component(key),
                urlencode_component(value)
            )
        })
        .collect::<Vec<_>>()
        .join("&");
    format!("{base}{path}?{encoded}")
}

/// `urllib.parse.quote_plus(value, safe="")`: UTF-8 bytes, unreserved
/// `A-Za-z0-9_.-~` kept, space as `+`, everything else `%XX` uppercase.
fn urlencode_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for &byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            other => {
                out.push('%');
                out.push(HEX[usize::from(other >> 4)] as char);
                out.push(HEX[usize::from(other & 0x0f)] as char);
            }
        }
    }
    out
}

/// The process-wide outbound client. `HttpEngine::system()` holds the TLS
/// configuration, so it is built once (`DECISIONS.md` D9).
fn engine() -> &'static HttpEngine {
    static ENGINE: OnceLock<HttpEngine> = OnceLock::new();
    ENGINE.get_or_init(HttpEngine::system)
}

/// `get_configuration_value([{"key": "UNSPLASH_ACCESS_KEY", "default":
/// os.environ.get("UNSPLASH_ACCESS_KEY")}])[0]`
/// (`plane/license/utils/instance_value.py:17-39`).
///
/// `None` means "falsy": an absent row with no environment value, an empty
/// value, or a value that could not be decrypted — every one of them makes the
/// view answer `[]`.
async fn access_key(ctx: &ViewCtx<'_>) -> Result<Option<String>, ViewError> {
    let environment = || std::env::var(KEY_NAME).ok();
    if !ctx.settings.skip_env_var {
        return Ok(environment().filter(|value| !value.is_empty()));
    }

    // The Python evaluates the whole table once per call; the values are
    // unparsed and untrimmed (`ENV.md` §3.4 rule 5).
    let rows = crate::common::client(ctx)?
        .query(plane_db::queries::LOAD_INSTANCE_CONFIGURATIONS.sql, &[])
        .await?;
    for row in &rows {
        let key: &str = row.try_get(1)?;
        if key != KEY_NAME {
            continue;
        }
        let value: Option<&str> = row.try_get(2)?;
        let is_encrypted: bool = row.try_get(4)?;
        let value = value.unwrap_or_default();
        let value = if is_encrypted {
            crate::common::fernet::decrypt_data(ctx.settings.secret_key.value(), value)
        } else {
            value.to_string()
        };
        return Ok(Some(value).filter(|value| !value.is_empty()));
    }
    // No row: the call site's default, which is the environment variable.
    Ok(environment().filter(|value| !value.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn the_search_url_encodes_params_in_order() {
        // `external/base.py:235-238`: params dict insertion order is
        // client_id, page, per_page, then query; requests urlencodes values.
        assert_eq!(
            request_url(BASE_URL, "key", Some("plane"), "2", "5"),
            "https://api.unsplash.com/search/photos/?client_id=key&page=2&per_page=5&query=plane"
        );
    }

    #[test]
    fn caller_query_values_cannot_add_or_override_parameters() {
        assert_eq!(
            request_url(BASE_URL, "key", Some("cats&client_id=other"), "2", "5"),
            "https://api.unsplash.com/search/photos/?client_id=key&page=2&per_page=5&query=cats%26client_id%3Dother"
        );
        // `quote_plus`: space becomes `+`, unreserved characters stay.
        assert_eq!(urlencode_component("a b/~._-é"), "a+b%2F~._-%C3%A9");
    }

    #[test]
    fn an_absent_or_empty_query_uses_the_photos_url() {
        // `if query:` — `False` and `""` are both falsy.
        let photos = "https://api.unsplash.com/photos/?client_id=key&page=1&per_page=20";
        assert_eq!(request_url(BASE_URL, "key", None, "1", "20"), photos);
        assert_eq!(request_url(BASE_URL, "key", Some(""), "1", "20"), photos);
    }

    /// The keyed branch, end to end, against a stub bound to `127.0.0.1`: the
    /// real handler's `fetch` builds the URL, the `UNSPLASH` preset's transport
    /// sends it, and the body is re-rendered the way DRF renders
    /// `resp.json()`. No request can reach `api.unsplash.com`.
    ///
    /// The preset keeps `requests`' environment-proxy behaviour (`DECISIONS.md`
    /// D9), so this test needs `127.0.0.1` to be outside any `HTTP_PROXY` —
    /// which is also what Python needs. CI sets no proxy variables.
    #[tokio::test]
    async fn the_keyed_branch_sends_the_preset_request_to_a_local_stub() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("local addr").port();
        let stub = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let read = socket.read(&mut chunk).await.expect("read");
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            let body = r#"[{"id":"x","width":640,"height":480,"ratio":1.3333333333333333}]"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.expect("write");
            socket.flush().await.expect("flush");
            String::from_utf8(request).expect("ascii request")
        });

        let base = format!("http://127.0.0.1:{port}");
        let response = fetch(&base, "test-key", Some("plane"), "3", "7")
            .await
            .expect("the stub answers");
        let recorded = stub.await.expect("stub task");

        // The request line is `requests`' encoded URL, in params order.
        assert!(
            recorded.starts_with(
                "GET /search/photos/?client_id=test-key&page=3&per_page=7&query=plane HTTP/1.1"
            ),
            "{recorded}"
        );
        let lower = recorded.to_ascii_lowercase();
        assert!(
            lower.contains("content-type: application/json"),
            "{recorded}"
        );
        assert!(
            lower.contains("user-agent: python-requests/2.33.0"),
            "{recorded}"
        );
        assert!(
            lower.contains("accept-encoding: gzip, deflate"),
            "{recorded}"
        );
        assert!(lower.contains("accept: */*"), "{recorded}");

        // The body is DRF's rendering of `resp.json()`: a Python float repr
        // (`1.3333333333333333`), compact separators.
        assert_eq!(response.status(), 200);
        let ViewResponse::Raw {
            content_type, body, ..
        } = response
        else {
            panic!("a raw response");
        };
        assert_eq!(content_type, APPLICATION_JSON);
        assert_eq!(
            String::from_utf8(body).expect("utf-8"),
            r#"[{"id":"x","width":640,"height":480,"ratio":1.3333333333333333}]"#
        );
    }

    /// The status is Unsplash's for valid JSON; a non-JSON body raises
    /// `requests.exceptions.JSONDecodeError` (a `ValueError`), answered 502
    /// `{"error":"Could not reach Unsplash"}`.
    #[tokio::test]
    async fn a_non_json_body_is_a_bad_gateway() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("local addr").port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut chunk = [0u8; 1024];
            let _ = socket.read(&mut chunk).await;
            socket
                .write_all(
                    b"HTTP/1.1 401 Unauthorized\r\nContent-Type: text/html\r\nContent-Length: 3\r\nConnection: close\r\n\r\nno!",
                )
                .await
                .expect("write");
        });
        let response = fetch(&format!("http://127.0.0.1:{port}"), "k", None, "1", "20")
            .await
            .expect("caught ValueError");
        let ViewResponse::Raw {
            status,
            content_type,
            body,
            ..
        } = response
        else {
            panic!("a raw response");
        };
        assert_eq!(status, 502);
        assert_eq!(content_type, APPLICATION_JSON);
        assert_eq!(
            String::from_utf8(body).expect("utf-8"),
            r#"{"error":"Could not reach Unsplash"}"#
        );
    }

    #[tokio::test]
    async fn a_request_error_is_a_bad_gateway() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("local addr").port();
        drop(listener);
        let response = fetch(&format!("http://127.0.0.1:{port}"), "k", None, "1", "20")
            .await
            .expect("caught RequestException");
        let ViewResponse::Raw {
            status,
            content_type,
            body,
            ..
        } = response
        else {
            panic!("a raw response");
        };
        assert_eq!(status, 502);
        assert_eq!(content_type, APPLICATION_JSON);
        assert_eq!(
            String::from_utf8(body).expect("utf-8"),
            r#"{"error":"Could not reach Unsplash"}"#
        );
    }

    /// `allow_redirects=False`: a 3xx is not followed; if its body is valid
    /// JSON the upstream status is returned, never a second request.
    #[tokio::test]
    async fn redirects_are_not_followed() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("local addr").port();
        let hits = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&hits);
        let target_port = port;
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                let mut chunk = [0u8; 1024];
                let _ = socket.read(&mut chunk).await;
                let body = "{}";
                let response = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{target_port}/other\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        let response = fetch(&format!("http://127.0.0.1:{port}"), "k", None, "1", "20")
            .await
            .expect("response rendered");
        assert_eq!(response.status(), 302);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }
}
