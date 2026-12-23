//! What keeps a web page off a node that asks nobody for a key (ROADMAP Z1).
//!
//! A node with authentication off trusts whoever can reach it, and on loopback that is every
//! program on the machine — the browser included, and so every page open in it. The same-origin
//! policy keeps such a page from *reading* the node's answers, and leaves two ways round it:
//!
//! - **DNS rebinding.** A page served from `http://evil.example:9480` points its own name at
//!   `127.0.0.1` once it is loaded. The browser takes the node for the page's own origin and
//!   hands it every answer. What gives it away is the `Host` header, which still says
//!   `evil.example`.
//! - **A cross-site POST.** A page may send one to any address with no preflight, as long as its
//!   content type is one a form could send. It cannot read the answer, and need not: the NDJSON
//!   stream route writes what it is sent, and `/_admin/memory/purge` takes no body at all. What
//!   gives it away is the `Origin` header, which a browser puts on every such request and a page
//!   cannot remove.
//!
//! Both are asked only while authentication is off. A key is itself the answer to both: a browser
//! attaches none by itself, so a page that holds none is refused by the gate behind this.

use std::collections::HashSet;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::uri::Authority;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::auth::KeyReloader;
use crate::http_server::error::AppError;

/// Suffixes no public name can end in, so no page can be served from one: `localhost` (RFC
/// 6761), `local` (RFC 6762, and the end of a Kubernetes service's full name), `internal`
/// (reserved by ICANN for private use) and `home.arpa` (RFC 8375).
const PRIVATE_SUFFIXES: &[&str] = &[".localhost", ".local", ".internal", ".home.arpa"];

/// Whose requests a node without authentication answers.
pub(crate) struct BrowserGuard {
    keyring: Arc<KeyReloader>,
    /// Names accepted beside the ones no page can hold, lowercase. `None` is `["*"]`: any.
    allowed_hosts: Option<HashSet<String>>,
    /// `cors_allowed_origins`, as written. `None` is `["*"]`: any.
    allowed_origins: Option<HashSet<String>>,
}

impl BrowserGuard {
    pub(crate) fn new(
        keyring: Arc<KeyReloader>,
        allowed_hosts: &[String],
        bind_address: &str,
        allowed_origins: &[String],
    ) -> Arc<Self> {
        let any = |list: &[String]| list.iter().any(|entry| entry == "*");
        Arc::new(Self {
            keyring,
            allowed_hosts: (!any(allowed_hosts)).then(|| {
                allowed_hosts
                    .iter()
                    .map(String::as_str)
                    // A node bound to a name is reached by it.
                    .chain([bind_address])
                    .map(canonical_name)
                    .collect()
            }),
            allowed_origins: (!any(allowed_origins))
                .then(|| allowed_origins.iter().cloned().collect()),
        })
    }

    /// Why this request is refused, if it is.
    fn refusal(&self, method: &Method, uri: &Uri, headers: &HeaderMap) -> Option<AppError> {
        // HTTP/2 names the host in the URI; HTTP/1.1 in the header. Each one present is checked,
        // so neither can vouch for the other. A request naming none is HTTP/1.0 or a bare
        // client: no browser omits it.
        let hosts = headers.get_all(header::HOST);
        let named = uri
            .authority()
            .map(|authority| authority.as_str())
            .into_iter()
            .chain(hosts.iter().map(|value| value.to_str().unwrap_or("")));
        for host in named {
            if !self.accepts_host(host) {
                return Some(AppError::with_status(
                    StatusCode::MISDIRECTED_REQUEST,
                    format!(
                        "this node has authentication off and does not answer to the host \
                         '{host}': a web page could reach it under a name of its own. Use an IP \
                         address or localhost, add the name to [network.http] allowed_hosts, or \
                         turn on [security]"
                    ),
                ));
            }
        }

        // Nothing is changed by the safe methods, and what they answer the browser withholds.
        if method.is_safe() {
            return None;
        }
        let origin = headers.get(header::ORIGIN)?.to_str().unwrap_or("");
        let own_page = || {
            let page = origin.split_once("://").map(|(_, authority)| authority);
            page.is_some_and(|page| {
                hosts
                    .iter()
                    .any(|host| host.as_bytes().eq_ignore_ascii_case(page.as_bytes()))
                    || uri
                        .authority()
                        .is_some_and(|host| host.as_str().eq_ignore_ascii_case(page))
            })
        };
        let listed = self
            .allowed_origins
            .as_ref()
            .is_none_or(|allowed| allowed.contains(origin));
        (!listed && !own_page()).then(|| {
            AppError::forbidden(format!(
                "this node has authentication off and refuses changes from the web page at \
                 '{origin}'. Add it to [network.http] cors_allowed_origins if it is yours, or \
                 turn on [security]"
            ))
        })
    }

    /// Whether no web page could be served from `host`, or the operator named it.
    fn accepts_host(&self, host: &str) -> bool {
        let Some(allowed) = &self.allowed_hosts else {
            return true;
        };
        let Ok(authority) = host.parse::<Authority>() else {
            return false;
        };
        let name = canonical_name(authority.host());
        is_private_host(&name) || allowed.contains(&name)
    }
}

/// A host as names are compared: lowercase, without the root's trailing dot.
fn canonical_name(name: &str) -> String {
    name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase()
}

/// Whether `name` (already canonical) is one no public DNS record can point at this node: an
/// address, which needs no lookup, a name of one label such as `localhost` or a container's, or
/// one under a suffix reserved for private use.
fn is_private_host(name: &str) -> bool {
    let address = name
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(name);
    address.parse::<std::net::IpAddr>().is_ok()
        || (!name.is_empty() && !name.contains('.'))
        || PRIVATE_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
}

/// Refuse, while authentication is off, a request only a web page would have sent.
pub(crate) async fn guard(
    State(guard): State<Arc<BrowserGuard>>,
    request: Request,
    next: Next,
) -> Response {
    // Asked per request: a key reload can turn authentication on or off.
    if !guard.keyring.current().enabled()
        && let Some(refusal) = guard.refusal(request.method(), request.uri(), request.headers())
    {
        return refusal.into_response();
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::SecurityConfig;
    use axum::http::HeaderValue;

    fn guard_with(hosts: &[&str], origins: &[&str]) -> Arc<BrowserGuard> {
        let owned = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        BrowserGuard::new(
            KeyReloader::for_test(SecurityConfig::default().load_keyring().expect("no keys")),
            &owned(hosts),
            "db.bound.example",
            &owned(origins),
        )
    }

    fn status(guard: &BrowserGuard, method: Method, headers: &[(&'static str, &str)]) -> u16 {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            map.append(*name, HeaderValue::from_str(value).unwrap());
        }
        guard
            .refusal(&method, &Uri::from_static("/_indexes"), &map)
            .map_or(200, |err| err.into_response().status().as_u16())
    }

    #[test]
    fn a_name_no_page_can_be_served_from_is_answered() {
        let guard = guard_with(&["DB.Example.com"], &[]);
        for host in [
            "127.0.0.1:9480",
            "10.1.2.3",
            "[::1]:9480",
            "[fe80::1]",
            "localhost",
            "LOCALHOST:9480",
            "localhost.:9480",
            "studio.localhost:9480",
            "cameodb-node1:9480",
            "nas.local",
            "cameodb.prod.svc.cluster.local:9480",
            "db.corp.internal",
            "db.home.arpa",
            // Named by the operator, and by the bind address.
            "db.example.com:9480",
            "db.bound.example:9480",
        ] {
            assert!(guard.accepts_host(host), "{host}");
        }
    }

    #[test]
    fn a_name_a_page_could_be_served_from_is_refused() {
        let guard = guard_with(&["db.example.com"], &[]);
        for host in [
            "evil.example",
            "evil.example:9480",
            "127.0.0.1.evil.example:9480",
            "localhost.evil.example",
            "db.example.com.evil.example",
            "sub.db.example.com",
            "notlocal.example.local.com",
            "user@",
            "a b",
            "",
            ".",
        ] {
            assert!(!guard.accepts_host(host), "{host:?}");
            assert_eq!(status(&guard, Method::GET, &[("host", host)]), 421);
        }
    }

    /// One good name does not vouch for a second, wherever the two are written.
    #[test]
    fn every_host_a_request_names_is_checked() {
        let guard = guard_with(&[], &[]);
        let twice = [("host", "localhost"), ("host", "evil.example")];
        assert_eq!(status(&guard, Method::GET, &twice), 421);

        let mut headers = HeaderMap::new();
        headers.insert("host", HeaderValue::from_static("localhost"));
        let absolute = Uri::from_static("http://evil.example/_indexes");
        assert!(guard.refusal(&Method::GET, &absolute, &headers).is_some());
        // HTTP/1.0 may name none.
        assert_eq!(status(&guard, Method::GET, &[]), 200);
    }

    #[test]
    fn a_change_from_another_sites_page_is_refused() {
        let guard = guard_with(&[], &["https://app.example.com"]);
        let from = |origin: &str, method: Method| {
            status(
                &guard,
                method,
                &[("host", "localhost:9480"), ("origin", origin)],
            )
        };
        for origin in [
            "https://evil.example",
            "null",
            "",
            "http://localhost:3000",
            "https://app.example.com.evil.example",
        ] {
            assert_eq!(from(origin, Method::POST), 403, "{origin:?}");
            assert_eq!(from(origin, Method::DELETE), 403, "{origin:?}");
            assert_eq!(from(origin, Method::GET), 200, "{origin:?}");
            // A preflight is CORS's to answer.
            assert_eq!(from(origin, Method::OPTIONS), 200, "{origin:?}");
        }
        assert_eq!(from("https://app.example.com", Method::POST), 200);
        assert_eq!(
            from("http://localhost:9480", Method::POST),
            200,
            "its own page"
        );
        // No browser: no `Origin`.
        assert_eq!(status(&guard, Method::POST, &[("host", "localhost")]), 200);
    }

    #[test]
    fn a_star_lifts_the_check_it_is_written_for() {
        let hosts = guard_with(&["*"], &[]);
        assert_eq!(
            status(&hosts, Method::GET, &[("host", "evil.example")]),
            200
        );
        let post = [("host", "localhost"), ("origin", "https://evil.example")];
        assert_eq!(status(&hosts, Method::POST, &post), 403);
        assert_eq!(status(&guard_with(&[], &["*"]), Method::POST, &post), 200);
    }
}
