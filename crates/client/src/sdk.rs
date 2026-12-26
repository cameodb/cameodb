use anyhow::{Context, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use reqwest::{Client, Response, Url, header};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use zeroize::Zeroize;

/// Which TLS verification to relax, and for which connection.
///
/// The two are deliberately separate. They were previously one flag, so asking to accept
/// a self-signed certificate on a *data source* also disabled verification on the
/// connection to CameoDB itself — a wider hole than anyone asked for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TlsTrust {
    /// Accept invalid certificates from the CameoDB server.
    pub insecure_server: bool,
    /// Accept invalid certificates from remote schema/data source URLs.
    pub insecure_source: bool,
}

/// Key shape, duplicated from the server's `auth.rs`.
///
/// The client cannot depend on the server crate, so these three constants are copied. They
/// are checked here so that a typo'd key fails on this side with a message that says what a
/// key looks like, instead of arriving as an indistinguishable 401. `auth.rs` remains the
/// authority: this side only ever *narrows* what gets sent, never widens what is accepted.
const KEY_PREFIX: &str = "cameo_v1_";
const KEY_BODY_LEN: usize = 43;

/// An API key held in the clear, on its way into an `Authorization` header.
///
/// Mirrors the server's `ApiKey`: redacted `Debug`, never serialized, scrubbed on drop.
pub struct Credential(String);

impl Credential {
    /// Accept a key typed on a command line, read from a file, or exported in the
    /// environment.
    pub fn parse(raw: &str) -> Result<Self> {
        let token = raw.trim();
        if token.is_empty() {
            bail!("API key is empty");
        }
        let shaped = token
            .strip_prefix(KEY_PREFIX)
            .is_some_and(|body| body.len() == KEY_BODY_LEN && body.chars().all(is_base64url));
        if !shaped {
            bail!(
                "that does not look like a CameoDB API key. Keys are '{KEY_PREFIX}' followed by \
                 {KEY_BODY_LEN} characters — `cameodb keygen --role reader` mints one"
            );
        }
        Ok(Self(token.to_string()))
    }

    /// Read a key from a file holding it and nothing else.
    pub fn from_file(path: &Path) -> Result<Self> {
        if !path.exists() {
            bail!("API key file not found: {}", path.display());
        }
        warn_if_key_file_is_readable_by_others(path);
        let contents = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read API key file: {}", path.display()))?;
        if contents.trim().lines().count() > 1 {
            bail!(
                "API key file holds {} lines: {}. It contains one key and nothing else",
                contents.trim().lines().count(),
                path.display()
            );
        }
        Self::parse(&contents).with_context(|| format!("in {}", path.display()))
    }

    /// The same non-reversible fingerprint the server logs, so a refusal on this side can be
    /// matched against the node's log without either end ever printing the key. Like the
    /// server's digest it covers the body alone, not the prefix.
    pub fn key_id(&self) -> String {
        Sha256::digest(&self.0.as_bytes()[KEY_PREFIX.len()..])
            .iter()
            .take(4)
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// The key itself, for the one place it is meant to go: shown once to whoever it was
    /// minted for, or written to the file they will read it from.
    pub fn expose(&self) -> &str {
        &self.0
    }

    fn header_value(&self) -> Result<header::HeaderValue> {
        let mut value = header::HeaderValue::from_str(&format!("Bearer {}", self.0))
            .context("API key contains characters that cannot go in a header")?;
        // Keeps the key out of reqwest's own logging, and is what makes reqwest drop the
        // header on a cross-host redirect rather than forwarding it to wherever a
        // misconfigured server points.
        value.set_sensitive(true);
        Ok(value)
    }
}

fn is_base64url(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Credential(<redacted:{}>)", self.key_id())
    }
}

impl Clone for Credential {
    /// Cloned when the interactive session rebuilds its HTTP client. Each clone scrubs
    /// itself on drop, so the copy is no longer lived than the original.
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl Drop for Credential {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// The server checks a `key_hash_file` for *group/other-writable* — a hash is public, only
/// tampering matters. A key file is the opposite: disclosure is the whole risk, so this
/// checks for readable-by-anyone-else.
#[cfg(unix)]
fn warn_if_key_file_is_readable_by_others(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::metadata(path) {
        let mode = meta.permissions().mode();
        if mode & 0o077 != 0 {
            eprintln!(
                "⚠️  {} is readable by other users (mode {:o}). chmod 600 it.",
                path.display(),
                mode & 0o777
            );
        }
    }
}

#[cfg(not(unix))]
fn warn_if_key_file_is_readable_by_others(_path: &Path) {}

/// True for `localhost`, `127.0.0.0/8` and `::1`.
///
/// `localhost` is taken at its word rather than resolved: a hosts file that points it
/// elsewhere is a machine already lost, and resolving here would mean a DNS lookup before
/// every client construction.
fn is_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

/// Refuse to put a bearer token on an unencrypted wire to another machine.
///
/// Loopback is exempt because the token never leaves the host, which is what makes the
/// single-node default (`http://localhost:9480` plus a key) work without a flag.
fn guard_plaintext(url: &Url, allowed: bool) -> Result<()> {
    if url.scheme() == "https" || is_loopback(url) || allowed {
        return Ok(());
    }
    bail!(
        "refusing to send an API key to {} over plaintext HTTP — anyone on the path can read \
         it and reuse it. Use https://, or pass --allow-plaintext-key if this hop is already \
         protected (an SSH tunnel, a service mesh)",
        url.origin().ascii_serialization()
    )
}

/// Scheme, host and port. A credential is bound to one of these.
pub fn origin_of(url: &str) -> String {
    match Url::parse(url) {
        Ok(url) => url.origin().ascii_serialization(),
        Err(_) => url.to_string(),
    }
}

/// How the client authenticates, and what it will risk to do so.
#[derive(Debug, Clone, Default)]
pub struct ClientAuth {
    pub credential: Option<Credential>,
    /// Send the key over plaintext HTTP to a non-loopback host.
    ///
    /// Separate from [`TlsTrust::insecure_server`] on purpose: that one accepts a bad
    /// certificate on a connection that is still encrypted, this one puts a bearer token on
    /// the wire in the clear. Granting one must not grant the other.
    pub allow_plaintext: bool,
}

/// A request the node answered with a non-success status.
///
/// The message is the one the call site would have written with `bail!`, and `Display`
/// reproduces it exactly — so nothing that prints an error sees a change. What it adds is
/// the status as a *number*, recoverable with `err.downcast_ref::<HttpFailure>()`.
///
/// That distinction is not cosmetic for a load generator. A node under overload sheds with
/// `503` before it ever reaches a handler and abandons a client with `408` when the request
/// timeout fires; a connection that never got an answer is a third thing. Counted together
/// as "errors" they say nothing, and the first two are the whole result of an open-loop run.
/// Recovering the code from the message text would work until someone reworded the message.
///
/// Carried as the error itself rather than as a `context` layer so the chain stays one deep
/// and `{:?}` prints what it always printed.
#[derive(Debug, Clone)]
pub struct HttpFailure {
    status: u16,
    message: String,
}

impl HttpFailure {
    fn new(status: reqwest::StatusCode, message: String) -> Self {
        Self {
            status: status.as_u16(),
            message,
        }
    }

    /// The HTTP status the node answered with.
    pub fn status(&self) -> u16 {
        self.status
    }
}

impl fmt::Display for HttpFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for HttpFailure {}

/// The status a failed call reports, if it failed with one.
///
/// `None` covers everything that never became an HTTP response — a refused connection, a
/// TLS failure, a read that timed out mid-body, a response whose JSON would not parse.
pub fn failure_status(error: &anyhow::Error) -> Option<u16> {
    error.downcast_ref::<HttpFailure>().map(HttpFailure::status)
}

/// What [`CameoClient::stream_index_ndjson`] had done with its body when it failed part-way: a
/// layer over the failure itself, whose status [`failure_status`] still gives. Read it with
/// [`stream_stopped`].
#[derive(Debug, Clone)]
pub struct StreamStopped {
    /// The answer a finished stream gives — `items_written`, `lines_received`, `batches`,
    /// `errors` and `suppressed_errors` — for what the node said of the whole body, every part
    /// of it.
    pub summary: JsonValue,
    pub at: StreamStop,
}

/// Where in its body, counted from the first line, a stream stopped. Every line before it was
/// written or is listed in the summary's `errors`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamStop {
    /// Nothing from this line on was written.
    Unwritten(u64),
    /// What was sent from this line on may have been written or not: the connection broke, the
    /// node timed out, or it failed without saying.
    Unconfirmed(u64),
}

impl fmt::Display for StreamStopped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let written = self.summary["items_written"].as_u64().unwrap_or(0);
        write!(f, "the stream stopped with {written} documents confirmed ")?;
        match self.at {
            StreamStop::Unwritten(line) => {
                write!(
                    f,
                    "written, and nothing from line {line} of its body on written"
                )
            }
            StreamStop::Unconfirmed(line) => write!(
                f,
                "written; from line {line} of its body on they may have been written or not"
            ),
        }
    }
}

/// How far a stream got before `error` stopped it. `None` when it stopped before any of its
/// body was taken: nothing was written.
pub fn stream_stopped(error: &anyhow::Error) -> Option<&StreamStopped> {
    error.downcast_ref::<StreamStopped>()
}

/// What a delete by query asks for besides the query: see [`CameoClient::delete_by_query`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeleteByQueryOptions {
    /// Most documents deleted without `confirm`; `None` is the node's `[search] delete_max_docs`.
    pub max_docs: Option<usize>,
    /// Delete even past `max_docs`, or without the count of a shard or node that gave none.
    pub confirm: bool,
    /// Count what would be deleted, and delete nothing.
    pub dry_run: bool,
    /// Commit at the end, so search reflects the delete at once.
    pub refresh: bool,
}

/// One search with every option named; see [`CameoClient::search_request`]. An option left `None` is
/// not sent, and the node applies its own default.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SearchRequest {
    pub query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Hits to skip before the first one returned: the page, where `limit` is its size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort: Option<storage::SortSpec>,
    /// Most elements kept of each array in a hit; `None` is the node's `[search]
    /// default_array_limit`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub array: Option<usize>,
    /// Most characters kept of each string in a hit. A hit that lost some names them under
    /// `_truncated_strings`, with their lengths.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chars: Option<usize>,
    /// Whether an array cut by `array` leads with the elements the query matched; `None` is the
    /// node's `[search] match_elements_first`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matches: Option<bool>,
    /// The lowest and highest value of fields, and the most frequent values of others with their
    /// counts, over every matching document, answered as `metrics`; with `limit: Some(0)`, the
    /// count and the measurements alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metrics: Option<storage::MetricsSpec>,
    /// A regex over one field's stored text (ROADMAP Y6): the hits are the query's documents
    /// whose text matches, each with its matching lines under `_grep`, and the answer says what
    /// was verified under `grep`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grep: Option<storage::grep::GrepSpec>,
}

#[derive(Debug, Clone)]
pub struct CameoClient {
    base_url: Url,
    http: Client,
    /// Separate client for fetching remote source files, so its trust settings cannot
    /// affect requests to the CameoDB server.
    source_http: Client,
    /// Kept for reporting only — the key itself rides in `http`'s default headers.
    credential: Option<Credential>,
    /// Whether a `429` is waited out; see [`Self::without_rate_waits`].
    wait_out_rates: bool,
}

impl CameoClient {
    pub fn new(url: &str) -> Result<Self> {
        Self::new_with_trust(url, TlsTrust::default())
    }

    pub fn new_with_trust(url: &str, trust: TlsTrust) -> Result<Self> {
        Self::new_with_options(url, trust, ClientAuth::default())
    }

    pub fn new_with_options(url: &str, trust: TlsTrust, auth: ClientAuth) -> Result<Self> {
        let base_url = Url::parse(url).context("Invalid URL")?;

        if let Some(credential) = &auth.credential {
            guard_plaintext(&base_url, auth.allow_plaintext)?;
            if trust.insecure_server && base_url.scheme() == "https" && !is_loopback(&base_url) {
                eprintln!(
                    "⚠️  Sending API key {} to {} with certificate verification disabled. \
                     Anyone able to present a certificate can read it.",
                    credential.key_id(),
                    base_url.host_str().unwrap_or("that host")
                );
            }
        }

        // Configure client for large file downloads with appropriate timeouts
        let build = |insecure: bool, credential: Option<&Credential>| -> Result<Client> {
            let mut builder = Client::builder()
                .timeout(std::time::Duration::from_secs(300)) // 5 minute timeout for large files
                .connect_timeout(std::time::Duration::from_secs(30))
                .pool_idle_timeout(std::time::Duration::from_secs(90));
            if insecure {
                builder = builder.danger_accept_invalid_certs(true);
            }
            if let Some(credential) = credential {
                // A default header rather than a per-call `.bearer_auth()`: every request
                // this client makes is to CameoDB, so there is no call site that could be
                // forgotten and none that should be exempt.
                let mut headers = header::HeaderMap::new();
                headers.insert(header::AUTHORIZATION, credential.header_value()?);
                builder = builder.default_headers(headers);
            }
            builder.build().context("Failed to build HTTP client")
        };

        Ok(Self {
            http: build(trust.insecure_server, auth.credential.as_ref())?,
            // Never carries the credential. A schema or data-source URL is somebody else's
            // host; the key it takes to write to CameoDB has no business going there.
            source_http: build(trust.insecure_source, None)?,
            base_url,
            credential: auth.credential,
            wait_out_rates: true,
        })
    }

    /// This client, answering a `429` with the `429` instead of waiting it out: for a caller that
    /// paces itself, or measures the node, to which the wait would read as the node's latency.
    #[must_use]
    pub fn without_rate_waits(mut self) -> Self {
        self.wait_out_rates = false;
        self
    }

    /// [`rate_wait`], or `None` from a client that does not wait.
    fn rate_wait(&self, response: &Response, refusals: u32) -> Option<std::time::Duration> {
        self.wait_out_rates
            .then(|| rate_wait(response, refusals))
            .flatten()
    }

    /// Fingerprint of the key in use, if any. Never the key.
    pub fn key_id(&self) -> Option<String> {
        self.credential.as_ref().map(Credential::key_id)
    }

    /// What to add to a refusal so the reader knows which side to fix.
    ///
    /// The server's own message says what the endpoint required; only this side knows
    /// whether a key was sent at all and which one, which is the part that turns "401
    /// Unauthorized" into something actionable.
    fn refusal_hint(&self, status: reqwest::StatusCode) -> String {
        match (status.as_u16(), self.credential.as_ref()) {
            (401, None) | (403, None) => format!(
                "\n  hint: no API key was sent. Pass --api-key-file <path>, --api-key <key>, or \
                 set CAMEODB_API_KEY, then retry against {}",
                self.base_url.origin().ascii_serialization()
            ),
            (401, Some(credential)) => format!(
                "\n  hint: key {} is not in this node's [security] keyring. `cameodb keygen` \
                 prints the stanza a node needs to accept a key",
                credential.key_id()
            ),
            (403, Some(credential)) => format!(
                "\n  hint: key {} authenticated, but its role or allowed_indexes do not cover \
                 this request",
                credential.key_id()
            ),
            _ => String::new(),
        }
    }

    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    /// Send `request`, and hand back the response if the node accepted it.
    ///
    /// A `429` is waited out and sent again, as its `Retry-After` says (R12): a rate limit then
    /// slows a caller down rather than failing it part-way. Every route but the NDJSON stream
    /// refuses before it does any work, so sending the same request again is safe; the stream
    /// resumes instead, in [`Self::stream_index_ndjson`]. A request whose body cannot be sent
    /// twice, a wait past [`MAX_RATE_WAIT`], or more than [`MAX_RATE_RETRIES`] refusals in a row
    /// are answered with the `429` itself.
    async fn send(&self, request: reqwest::RequestBuilder, what: &str) -> Result<Response> {
        let response = self.answer(request, what).await?;
        self.checked(response, what).await
    }

    /// The node's answer to `request`, whatever its status, a `429` waited out as [`Self::send`]
    /// describes.
    async fn answer(&self, request: reqwest::RequestBuilder, what: &str) -> Result<Response> {
        let mut request = request;
        let mut refusals = 0;
        loop {
            let again = request.try_clone();
            let response = request
                .send()
                .await
                .with_context(|| format!("{what} failed: the request could not be sent"))?;
            if let (Some(again), Some(wait)) = (again, self.rate_wait(&response, refusals)) {
                tokio::time::sleep(wait).await;
                refusals += 1;
                request = again;
                continue;
            }
            return Ok(response);
        }
    }

    /// The response if the node accepted the request, or its refusal as an [`HttpFailure`]: the
    /// status, what failed, the readable part of the body, and which side to fix. Every request
    /// this client makes is refused this one way, so a caller can act on the status of any of
    /// them — a `409` from a schema change as much as a `503` from a search.
    async fn checked(&self, response: Response, what: &str) -> Result<Response> {
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let text = response.text().await.unwrap_or_default();
        Err(HttpFailure::new(
            status,
            format!(
                "{what} failed: {status} - {}{}",
                refusal_text(&text),
                self.refusal_hint(status)
            ),
        )
        .into())
    }

    /// [`Self::send`], and the answer read as `T`.
    async fn send_json<T: serde::de::DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
        what: &str,
    ) -> Result<T> {
        self.send(request, what)
            .await?
            .json()
            .await
            .with_context(|| format!("{what}: the answer could not be read"))
    }

    pub async fn health(&self) -> Result<HealthResponse> {
        let url = self.base_url.join("_cluster/health")?;
        self.send_json(self.http.get(url), "Health check").await
    }

    pub async fn list_indexes(&self, include_data_size: bool) -> Result<ListIndexesResponse> {
        let mut url = self.base_url.join("_indexes")?;
        if include_data_size {
            url.set_query(Some("data_size=true"));
        }
        self.send_json(self.http.get(url), "Listing indexes").await
    }

    /// Run a search, optionally taking one page of the result.
    ///
    /// `offset` is the paging half of `limit`: with `limit` as the page size, page N starts at
    /// `offset = N * limit`. The node bounds `offset + limit` by its `max_search_limit`, since
    /// it fetches that many hits to serve the page, so a deep page is refused for the same
    /// reason a large limit is. `None` and `Some(0)` mean the same thing.
    ///
    /// The same values can be written into the query itself — `limit 10 offset 20` — which is
    /// how the REPL expresses them; passing them here wins over the inline form.
    pub async fn search(
        &self,
        index: &str,
        query: &str,
        limit: Option<usize>,
        offset: Option<usize>,
        fields: Option<Vec<String>>,
        sort: Option<storage::SortSpec>,
    ) -> Result<JsonValue> {
        self.search_request(
            index,
            &SearchRequest {
                query: query.to_string(),
                limit,
                offset,
                fields,
                sort,
                ..SearchRequest::default()
            },
        )
        .await
    }

    /// Run a search described in full: [`search`](Self::search)'s options, and the ones it does not
    /// take positionally — `metrics`, the min, max and counted values of fields over every match.
    pub async fn search_request(&self, index: &str, request: &SearchRequest) -> Result<JsonValue> {
        let url = self.base_url.join(&format!("api/{}/search", index))?;
        self.send_json(self.http.post(url).json(request), "Search")
            .await
    }

    pub async fn get_index_config(&self, index: &str) -> Result<IndexConfigResponse> {
        let url = self.base_url.join(&format!("api/{}/_config", index))?;
        self.send_json(self.http.get(url), "Reading the index config")
            .await
    }

    /// The index's schema, or `None` when the node answers that it has none (`404`). Any other
    /// failure is an error: a node that could not be asked, or could not canvass its peers, has
    /// not said the index is absent.
    pub async fn find_index_config(&self, index: &str) -> Result<Option<IndexConfigResponse>> {
        const WHAT: &str = "Reading the index config";
        let url = self.base_url.join(&format!("api/{}/_config", index))?;
        let response = self
            .http
            .get(url)
            .send()
            .await
            .with_context(|| format!("{WHAT} failed: the request could not be sent"))?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        self.checked(response, WHAT)
            .await?
            .json()
            .await
            .map(Some)
            .with_context(|| format!("{WHAT}: the answer could not be read"))
    }

    /// Declare the index's schema. A schema that changes a built column of an index holding
    /// documents is refused `409`, readable through [`failure_status`].
    pub async fn put_index_config(&self, index: &str, config: &JsonValue) -> Result<()> {
        let url = self.base_url.join(&format!("api/{}/_config", index))?;
        self.send(self.http.put(url).json(config), "Setting the index config")
            .await
            .map(drop)
    }

    pub async fn delete_index(&self, index: &str, delete_schema: bool) -> Result<JsonValue> {
        let mut url = self.base_url.join(&format!("api/{}", index))?;
        if delete_schema {
            url.set_query(Some("delete_schema=true"));
        }
        self.send_json(self.http.delete(url), "Delete index").await
    }

    /// Write a single document.
    ///
    /// `routing_key` decides which shard owns the document; passing `None` lets the node
    /// default it to `id`, which keeps the write a unicast to one shard rather than a
    /// broadcast. Pass one explicitly to co-locate related documents on a shard.
    ///
    /// For loading many documents, prefer [`Self::bulk_index`] or
    /// [`Self::stream_index_ndjson`] — one request per document spends most of its time on
    /// round trips. This exists for the case where a single write is the actual operation,
    /// and for measuring what one write costs.
    pub async fn write_document(
        &self,
        index: &str,
        id: &str,
        doc: &JsonValue,
        routing_key: Option<&str>,
    ) -> Result<JsonValue> {
        let url = self.base_url.join(&format!("api/{}/document", index))?;
        let mut payload = serde_json::json!({ "id": id, "doc": doc });
        if let Some(key) = routing_key {
            payload["routing_key"] = JsonValue::String(key.to_string());
        }
        self.send_json(self.http.put(url).json(&payload), "Write")
            .await
    }

    /// Remove one document by its key.
    ///
    /// `routing_key` is needed only where the index routes by a field that is not the document
    /// key — a tenant or a customer id. On a default index, and on one with a shadow key such as
    /// `sha1`, the key routes on its own and `None` is correct.
    ///
    /// Idempotent: an id the index does not hold is answered as deleted, the same way writing
    /// over an existing document is answered as created. An index that does not exist is a 404.
    pub async fn delete_document(
        &self,
        index: &str,
        id: &str,
        routing_key: Option<&str>,
    ) -> Result<JsonValue> {
        let mut url = self.base_url.join(&format!("api/{}/document", index))?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("id", id);
            if let Some(key) = routing_key {
                query.append_pair("routing_key", key);
            }
        }
        self.send_json(self.http.delete(url), "Delete document")
            .await
    }

    /// Remove many documents by key, in one request.
    ///
    /// Each entry is either a bare id or `{"id": …, "routing_key": …}`, the latter for an index
    /// that routes by a field other than the key. Ids belonging to different shards are grouped
    /// and dispatched by the node, so one call covers a batch that spans the cluster.
    ///
    /// The reply counts what was deleted and lists per-id errors: an id that cannot be routed is
    /// reported against that id rather than failing the batch. `status` is `ok` only when every
    /// id was applied, as in [`Self::bulk_index`].
    pub async fn delete_documents(&self, index: &str, ids: &[JsonValue]) -> Result<JsonValue> {
        let url = self.base_url.join(&format!("api/{}/_bulk/delete", index))?;
        self.send_json(self.http.post(url).json(&ids), "Bulk delete")
            .await
    }

    /// Delete the documents `query` matches (`POST /api/{index}/delete`).
    ///
    /// Exact clauses only — the node refuses anything else, and a query with a dropped clause.
    /// A match larger than the limit is answered, not raised: the `409` body comes back as `Ok`,
    /// with `"code": "delete_limit_exceeded"` and the `"matched"` count, since the count is what
    /// the caller decides on before sending the same request with `confirm`. Without `confirm`, a
    /// count that a shard or a node is missing from is an error, a `503` naming what is missing,
    /// and nothing was deleted.
    pub async fn delete_by_query(
        &self,
        index: &str,
        query: &str,
        options: &DeleteByQueryOptions,
    ) -> Result<JsonValue> {
        let url = self.base_url.join(&format!("api/{}/delete", index))?;
        let mut body = serde_json::json!({"query": query});
        if let Some(max_docs) = options.max_docs {
            body["max_docs"] = serde_json::json!(max_docs);
        }
        for (flag, on) in [
            ("confirm", options.confirm),
            ("dry_run", options.dry_run),
            ("refresh", options.refresh),
        ] {
            if on {
                body[flag] = serde_json::json!(true);
            }
        }
        let response = self
            .answer(self.http.post(url).json(&body), "Delete by query")
            .await?;
        if response.status() == reqwest::StatusCode::CONFLICT {
            return response
                .json()
                .await
                .context("Delete by query: the answer could not be read");
        }
        self.checked(response, "Delete by query")
            .await?
            .json()
            .await
            .context("Delete by query: the answer could not be read")
    }

    /// Write many documents in one request (`POST /api/{index}/_bulk`).
    ///
    /// `Ok` is the node's account of the batch, not that all of it was written: documents are
    /// stored or refused one by one. `status` is `ok` when every one was stored, and `partial` or
    /// `failed` (HTTP `207`) when `errors` has a reason, `document N: …`, for each that was not.
    pub async fn bulk_index(&self, index: &str, batch: &[JsonValue]) -> Result<JsonValue> {
        let url = self.base_url.join(&format!("api/{}/_bulk", index))?;
        self.send_json(self.http.post(url).json(batch), "Bulk ingest")
            .await
    }

    /// Stream NDJSON into `index`, and the node's summary of it.
    ///
    /// A `429` from a spent write allowance may come after part of the body was written, so the
    /// body is not sent again whole (R12): the summary's `resume_from_line` says where the
    /// unwritten part starts, and after the wait `Retry-After` gives, only that part is sent.
    /// The answer adds up every part: `items_written` and `errors` are the whole body's, and a
    /// reason's `line N` counts from the start of `body`. As in [`Self::bulk_index`], `Ok` can
    /// hold a `status` of `partial` or `failed`. A node that names no resume line is
    /// sent the body again only if it wrote none of it; otherwise its `429` is returned.
    ///
    /// A failure after some of the body may have been written carries how far it got; see
    /// [`stream_stopped`]. Lines after a [`StreamStop`] are safe to send again: a row replaces
    /// the one with its id.
    pub async fn stream_index_ndjson(&self, index: &str, body: Vec<u8>) -> Result<JsonValue> {
        const WHAT: &str = "Streaming ingest";
        let url = self
            .base_url
            .join(&format!("api/{}/document/stream", index))?;
        let mut part = body;
        // Lines of `body` before `part`, every one written or listed in `settled`.
        let mut offset: u64 = 0;
        let mut settled = StreamTotals::default();
        let mut refusals = 0;
        loop {
            let sent = self
                .http
                .post(url.clone())
                .header(header::CONTENT_TYPE, "application/x-ndjson")
                .body(part.clone())
                .send()
                .await;
            let response = match sent {
                Ok(response) => response,
                Err(err) => {
                    // Never connected, so none of this part was taken.
                    let at = if err.is_connect() {
                        StreamStop::Unwritten(offset + 1)
                    } else {
                        StreamStop::Unconfirmed(offset + 1)
                    };
                    let err = anyhow::Error::new(err)
                        .context(format!("{WHAT} failed: the request could not be sent"));
                    return Err(settled.stopped(err, at));
                }
            };
            let status = response.status();
            if status.is_success() {
                let mut answer: JsonValue = match response.json().await {
                    Ok(answer) => answer,
                    Err(err) => {
                        let err = anyhow::Error::new(err)
                            .context(format!("{WHAT}: the answer could not be read"));
                        return Err(settled.stopped(err, StreamStop::Unconfirmed(offset + 1)));
                    }
                };
                if offset > 0 {
                    settled.add(&answer, offset, None);
                    settled.write_into(&mut answer);
                }
                return Ok(answer);
            }

            let wait = self.rate_wait(&response, refusals);
            let text = response.text().await.unwrap_or_default();
            let summary: JsonValue = serde_json::from_str(&text).unwrap_or(JsonValue::Null);
            let counted = summary["items_written"].is_u64();
            let resume = match summary["resume_from_line"].as_u64() {
                Some(line) if line >= 1 => Some(line),
                // Refused before any of the body was taken: a `4xx`, but for the two that can
                // come once it is being written, when what was written is not said.
                _ if !counted
                    && status.is_client_error()
                    && status != reqwest::StatusCode::REQUEST_TIMEOUT
                    && status != reqwest::StatusCode::PAYLOAD_TOO_LARGE =>
                {
                    Some(1)
                }
                _ if counted
                    && summary["items_written"] == 0
                    && summary["errors"].as_array().is_none_or(Vec::is_empty) =>
                {
                    Some(1)
                }
                _ => None,
            };
            if counted {
                settled.add(
                    &summary,
                    offset,
                    resume.map(|resume| (resume, lines_before(&part, resume))),
                );
            }
            if let (Some(wait), Some(resume)) = (wait, resume) {
                part = part.split_off(line_start(&part, resume));
                offset += resume - 1;
                // A refusal that let nothing through counts towards giving up; one that moved
                // the load on does not.
                refusals = if resume > 1 { 0 } else { refusals + 1 };
                tokio::time::sleep(wait).await;
                continue;
            }
            // The reason alone where the body carries counts: they are this part's, and the
            // whole body's are said with them.
            let reason = match summary["error"].as_str() {
                Some(reason) if counted => reason.to_string(),
                _ => refusal_text(&text),
            };
            let failure = HttpFailure::new(
                status,
                format!(
                    "{WHAT} failed: {status} - {reason}{}",
                    self.refusal_hint(status)
                ),
            );
            let at = match resume {
                Some(resume) => StreamStop::Unwritten(offset + resume),
                None => StreamStop::Unconfirmed(offset + 1),
            };
            return Err(settled.stopped(failure.into(), at));
        }
    }

    /// Client for fetching remote schema/data sources. It carries no API key: the node's own
    /// client is deliberately not handed out, so a source URL never receives the key. Governed by
    /// `--insecure-source`, never by `--insecure`.
    pub fn source_http(&self) -> &Client {
        &self.source_http
    }

    pub async fn admin_memory_stats(&self) -> Result<AdminMemoryResponse> {
        let url = self.base_url.join("_admin/memory")?;
        self.send_json(self.http.get(url), "Admin memory stats")
            .await
    }

    pub async fn admin_memory_purge(&self, force: bool) -> Result<AdminMemoryResponse> {
        let mut url = self.base_url.join("_admin/memory/purge")?;
        if force {
            url.query_pairs_mut().append_pair("force", "true");
        }
        self.send_json(self.http.post(url), "Admin memory purge")
            .await
    }

    pub async fn admin_index_commit(&self, index: &str) -> Result<AdminIndexCommitResponse> {
        let url = self
            .base_url
            .join(&format!("_admin/index/{}/commit", index))?;
        self.send_json(self.http.post(url), "Admin index commit")
            .await
    }

    /// Merge each shard's segments of `index` into one, dropping its deleted documents.
    ///
    /// Returns once every shard has started; the merges finish in the background, and each
    /// shard logs "Merge complete" with the size it ended at.
    pub async fn admin_index_merge(&self, index: &str) -> Result<AdminIndexMergeResponse> {
        let url = self
            .base_url
            .join(&format!("_admin/index/{}/merge", index))?;
        self.send_json(self.http.post(url), "Admin index merge")
            .await
    }

    pub async fn admin_index_evict_writer(
        &self,
        index: &str,
    ) -> Result<AdminIndexEvictWriterResponse> {
        let url = self
            .base_url
            // Hyphen, not underscore: the route is `/_admin/index/{index}/evict-writer`.
            .join(&format!("_admin/index/{}/evict-writer", index))?;
        self.send_json(self.http.post(url), "Admin index evict-writer")
            .await
    }

    pub async fn admin_worker_stats(&self) -> Result<AdminWorkersResponse> {
        let url = self.base_url.join("_admin/workers")?;
        self.send_json(self.http.get(url), "Admin workers stats")
            .await
    }

    // Keys and tenants managed through the node. Every change takes the revision the caller
    // last saw as `if_match`: `Some` has a change that lost a race refused `412` rather than
    // applied over someone else's, readable through [`failure_status`].

    /// The keys the node manages with no tenant: users and agents, each scoped by its own
    /// `allowed_indexes`.
    pub async fn list_keys(&self) -> Result<ManagedKeysResponse> {
        let url = self.base_url.join("_keys")?;
        self.send_json(self.http.get(url), "Listing keys").await
    }

    /// Mint a key with no tenant. The response is the only time the key is seen.
    pub async fn create_key(
        &self,
        request: &KeyRequest,
        if_match: Option<u64>,
    ) -> Result<MintedKey> {
        let url = self.base_url.join("_keys")?;
        let builder = with_if_match(self.http.post(url).json(request), if_match);
        self.send_json(builder, "Minting a key").await
    }

    /// Rewrite the `allowed_indexes` of a key with no tenant. The holder keeps the key it has;
    /// the new scope holds from its next request on.
    pub async fn update_key_indexes(
        &self,
        key_id: &str,
        allowed_indexes: &[String],
        if_match: Option<u64>,
    ) -> Result<ManagedKeysResponse> {
        self.update_key(key_id, &KeyPatchRequest::indexes(allowed_indexes), if_match)
            .await
    }

    /// Change a key with no tenant in place: its indexes, whether it is suspended, when it
    /// expires. The holder keeps the key it has; the change holds from its next request on.
    pub async fn update_key(
        &self,
        key_id: &str,
        patch: &KeyPatchRequest,
        if_match: Option<u64>,
    ) -> Result<ManagedKeysResponse> {
        let url = self.base_url.join(&format!("_keys/{key_id}"))?;
        let builder = with_if_match(self.http.patch(url).json(patch), if_match);
        self.send_json(builder, "Changing a key").await
    }

    /// Revoke a key with no tenant; it fails from its next request on.
    pub async fn revoke_key(
        &self,
        key_id: &str,
        if_match: Option<u64>,
    ) -> Result<ManagedKeysResponse> {
        let url = self.base_url.join(&format!("_keys/{key_id}"))?;
        let builder = with_if_match(self.http.delete(url), if_match);
        self.send_json(builder, "Revoking a key").await
    }

    /// Every tenant the caller may manage.
    pub async fn list_tenants(&self) -> Result<TenantsResponse> {
        let url = self.base_url.join("_tenants")?;
        self.send_json(self.http.get(url), "Listing tenants").await
    }

    /// One tenant: its settings, its keys and the indexes it owns.
    pub async fn get_tenant(&self, tenant: &str) -> Result<TenantResponse> {
        let url = self.base_url.join(&format!("_tenants/{tenant}"))?;
        self.send_json(self.http.get(url), "Reading a tenant").await
    }

    /// Create a tenant, or change its settings; an omitted field keeps its value.
    pub async fn put_tenant(
        &self,
        tenant: &str,
        request: &TenantRequest,
        if_match: Option<u64>,
    ) -> Result<TenantResponse> {
        let url = self.base_url.join(&format!("_tenants/{tenant}"))?;
        let builder = with_if_match(self.http.put(url).json(request), if_match);
        self.send_json(builder, "Setting a tenant").await
    }

    /// Remove a tenant and its keys. Refused `409` while it owns an index.
    pub async fn delete_tenant(&self, tenant: &str, if_match: Option<u64>) -> Result<()> {
        let url = self.base_url.join(&format!("_tenants/{tenant}"))?;
        let builder = with_if_match(self.http.delete(url), if_match);
        self.send(builder, "Deleting a tenant").await.map(drop)
    }

    /// Mint a key in a tenant. The response is the only time the key is seen.
    pub async fn create_tenant_key(
        &self,
        tenant: &str,
        request: &KeyRequest,
        if_match: Option<u64>,
    ) -> Result<MintedKey> {
        let url = self.base_url.join(&format!("_tenants/{tenant}/keys"))?;
        let builder = with_if_match(self.http.post(url).json(request), if_match);
        self.send_json(builder, "Minting a tenant key").await
    }

    /// Revoke one of a tenant's keys.
    pub async fn revoke_tenant_key(
        &self,
        tenant: &str,
        key_id: &str,
        if_match: Option<u64>,
    ) -> Result<TenantResponse> {
        let url = self
            .base_url
            .join(&format!("_tenants/{tenant}/keys/{key_id}"))?;
        let builder = with_if_match(self.http.delete(url), if_match);
        self.send_json(builder, "Revoking a tenant key").await
    }

    /// Rewrite the `allowed_indexes` of one of a tenant's keys, within the tenant's scope. The
    /// holder keeps the key it has; the new scope holds from its next request on.
    pub async fn update_tenant_key_indexes(
        &self,
        tenant: &str,
        key_id: &str,
        allowed_indexes: &[String],
        if_match: Option<u64>,
    ) -> Result<TenantResponse> {
        let patch = KeyPatchRequest::indexes(allowed_indexes);
        self.update_tenant_key(tenant, key_id, &patch, if_match)
            .await
    }

    /// Change one of a tenant's keys in place: its indexes, within the tenant's scope, whether
    /// it is suspended, when it expires. The holder keeps the key it has.
    pub async fn update_tenant_key(
        &self,
        tenant: &str,
        key_id: &str,
        patch: &KeyPatchRequest,
        if_match: Option<u64>,
    ) -> Result<TenantResponse> {
        let url = self
            .base_url
            .join(&format!("_tenants/{tenant}/keys/{key_id}"))?;
        let builder = with_if_match(self.http.patch(url).json(patch), if_match);
        self.send_json(builder, "Changing a tenant key").await
    }

    /// Give `tenant` an index no tenant owns: counted, listed and owned as its own from now on.
    /// Refused `409` while another tenant owns it, `400` outside the tenant's scope, and `403`
    /// past its `max_indexes` or `max_bytes`.
    pub async fn adopt_index(&self, tenant: &str, index: &str) -> Result<IndexOwnerResponse> {
        let url = self
            .base_url
            .join(&format!("_tenants/{tenant}/indexes/{index}"))?;
        self.send_json(self.http.put(url), "Adopting an index")
            .await
    }

    /// Take an index from `tenant`. The index and its documents stay, owned by nobody.
    pub async fn release_index(&self, tenant: &str, index: &str) -> Result<IndexOwnerResponse> {
        let url = self
            .base_url
            .join(&format!("_tenants/{tenant}/indexes/{index}"))?;
        self.send_json(self.http.delete(url), "Releasing an index")
            .await
    }

    /// Every MCP text the node sends, which are edited, and the placeholders one may use.
    pub async fn list_mcp_texts(&self) -> Result<JsonValue> {
        let url = self.base_url.join("_mcp/texts")?;
        self.send_json(self.http.get(url), "Listing the MCP texts")
            .await
    }

    /// One MCP text: the template sent now, the default it replaces, and what it was before.
    pub async fn get_mcp_text(&self, name: &str) -> Result<McpTextResponse> {
        let url = self.mcp_text_url(name)?;
        self.send_json(self.http.get(url), "Reading an MCP text")
            .await
    }

    /// Replace an MCP text on every node.
    pub async fn set_mcp_text(
        &self,
        name: &str,
        text: &str,
        if_match: Option<u64>,
    ) -> Result<JsonValue> {
        let body = serde_json::json!({ "text": text });
        let builder = self.http.put(self.mcp_text_url(name)?).json(&body);
        self.send_json(with_if_match(builder, if_match), "Setting an MCP text")
            .await
    }

    /// Put back what an MCP text was at `revision`, on every node.
    pub async fn restore_mcp_text(
        &self,
        name: &str,
        revision: u64,
        if_match: Option<u64>,
    ) -> Result<JsonValue> {
        let body = serde_json::json!({ "restore": revision });
        let builder = self.http.put(self.mcp_text_url(name)?).json(&body);
        self.send_json(with_if_match(builder, if_match), "Restoring an MCP text")
            .await
    }

    /// Send the compiled-in default of an MCP text again, on every node.
    pub async fn reset_mcp_text(&self, name: &str, if_match: Option<u64>) -> Result<JsonValue> {
        let builder = self.http.delete(self.mcp_text_url(name)?);
        self.send_json(with_if_match(builder, if_match), "Resetting an MCP text")
            .await
    }

    /// Every answer shape that is set: what an index answers over MCP to a call that does not
    /// say, for one index or, as `*`, for all.
    pub async fn list_answer_shapes(&self) -> Result<JsonValue> {
        let url = self.base_url.join("_mcp/shapes")?;
        self.send_json(self.http.get(url), "Listing the answer shapes")
            .await
    }

    /// The answer shape of one index, or of `*`: what is set, what is in effect, and what it was.
    pub async fn get_answer_shape(&self, index: &str) -> Result<AnswerShapeResponse> {
        let url = self.answer_shape_url(index)?;
        self.send_json(self.http.get(url), "Reading an answer shape")
            .await
    }

    /// Replace the answer shape of one index, or of `*`, on every node.
    pub async fn set_answer_shape(
        &self,
        index: &str,
        shape: &AnswerShape,
        if_match: Option<u64>,
    ) -> Result<AnswerShapeResponse> {
        let body = serde_json::json!({ "shape": shape });
        let builder = self.http.put(self.answer_shape_url(index)?).json(&body);
        self.send_json(with_if_match(builder, if_match), "Setting an answer shape")
            .await
    }

    /// Put back what an answer shape was at `revision`, on every node.
    pub async fn restore_answer_shape(
        &self,
        index: &str,
        revision: u64,
        if_match: Option<u64>,
    ) -> Result<AnswerShapeResponse> {
        let body = serde_json::json!({ "restore": revision });
        let builder = self.http.put(self.answer_shape_url(index)?).json(&body);
        self.send_json(
            with_if_match(builder, if_match),
            "Restoring an answer shape",
        )
        .await
    }

    /// Set nothing for an index, or for `*`, on every node.
    pub async fn reset_answer_shape(
        &self,
        index: &str,
        if_match: Option<u64>,
    ) -> Result<AnswerShapeResponse> {
        let builder = self.http.delete(self.answer_shape_url(index)?);
        self.send_json(
            with_if_match(builder, if_match),
            "Resetting an answer shape",
        )
        .await
    }

    fn answer_shape_url(&self, index: &str) -> Result<Url> {
        Ok(self.base_url.join(&format!("_mcp/shapes/{index}"))?)
    }

    fn mcp_text_url(&self, name: &str) -> Result<Url> {
        Ok(self.base_url.join(&format!("_mcp/texts/{name}"))?)
    }

    /// Studio's files: which are changed, whether those are served, and what was changed before;
    /// with what they hold when `content` asks for it.
    pub async fn studio_files(&self, content: Option<StudioContent>) -> Result<StudioFiles> {
        let mut url = self.base_url.join("_studio/files")?;
        if let Some(content) = content {
            url.set_query(Some(match content {
                StudioContent::Changed => "content=changed",
                StudioContent::BuiltIn => "content=built_in",
            }));
        }
        self.send_json(self.http.get(url), "Reading Studio's files")
            .await
    }

    /// Serve `files` on every node in place of all that was changed before. Those that are as the
    /// node came with them are left out. `fingerprint` is that of the files they were made from
    /// ([`StudioFiles::fingerprint`]): refused `409` where the node came with others.
    pub async fn set_studio_files(
        &self,
        files: &BTreeMap<String, Vec<u8>>,
        fingerprint: Option<&str>,
        if_match: Option<u64>,
    ) -> Result<StudioFiles> {
        let files: BTreeMap<&str, StudioBody> = files
            .iter()
            .map(|(name, body)| (name.as_str(), StudioBody::of(body)))
            .collect();
        let body = serde_json::json!({ "files": files, "fingerprint": fingerprint });
        self.put_studio_files(&body, if_match, "Changing Studio's files")
            .await
    }

    /// Serve the changed files a node keeps and does not serve ([`StudioFiles::why_not`]).
    pub async fn accept_studio_files(&self, if_match: Option<u64>) -> Result<StudioFiles> {
        let body = serde_json::json!({ "accept": true });
        self.put_studio_files(&body, if_match, "Accepting Studio's files")
            .await
    }

    /// Put back the changed files of `revision`, on every node.
    pub async fn restore_studio_files(
        &self,
        revision: u64,
        if_match: Option<u64>,
    ) -> Result<StudioFiles> {
        let body = serde_json::json!({ "restore": revision });
        self.put_studio_files(&body, if_match, "Restoring Studio's files")
            .await
    }

    /// Serve the files the node came with again, on every node.
    pub async fn reset_studio_files(&self, if_match: Option<u64>) -> Result<StudioFiles> {
        let builder = self.http.delete(self.base_url.join("_studio/files")?);
        self.send_json(with_if_match(builder, if_match), "Resetting Studio's files")
            .await
    }

    async fn put_studio_files(
        &self,
        body: &JsonValue,
        if_match: Option<u64>,
        what: &str,
    ) -> Result<StudioFiles> {
        let builder = self
            .http
            .put(self.base_url.join("_studio/files")?)
            .json(body);
        self.send_json(with_if_match(builder, if_match), what).await
    }

    /// Every group the caller's scope covers, and the groups file's revision.
    pub async fn list_groups(&self) -> Result<GroupsResponse> {
        let url = self.base_url.join("_groups")?;
        self.send_json(self.http.get(url), "Listing groups").await
    }

    /// One group: its list as written, and what it reaches.
    pub async fn get_group(&self, group: &str) -> Result<GroupResponse> {
        let url = self.base_url.join(&format!("_groups/{group}"))?;
        self.send_json(self.http.get(url), "Reading a group").await
    }

    /// Create a group, or replace its list: index names, prefixes ending in `*`, and other
    /// groups written `@name`. Every key and tenant naming the group reaches the new list.
    pub async fn put_group(
        &self,
        group: &str,
        indexes: &[String],
        if_match: Option<u64>,
    ) -> Result<GroupResponse> {
        let url = self.base_url.join(&format!("_groups/{group}"))?;
        let body = serde_json::json!({ "indexes": indexes });
        let builder = with_if_match(self.http.put(url).json(&body), if_match);
        self.send_json(builder, "Setting a group").await
    }

    /// Remove a group. Refused `409` while a key, a tenant or another group names it.
    pub async fn delete_group(&self, group: &str, if_match: Option<u64>) -> Result<GroupsResponse> {
        let url = self.base_url.join(&format!("_groups/{group}"))?;
        let builder = with_if_match(self.http.delete(url), if_match);
        self.send_json(builder, "Deleting a group").await
    }
}

fn with_if_match(
    builder: reqwest::RequestBuilder,
    if_match: Option<u64>,
) -> reqwest::RequestBuilder {
    match if_match {
        Some(revision) => builder.header(header::IF_MATCH, revision.to_string()),
        None => builder,
    }
}

/// The most `429`s in a row a request waits out before the refusal is returned (R12).
pub const MAX_RATE_RETRIES: u32 = 20;

/// The longest single wait a `429` is obeyed for; one asking longer is returned instead.
pub const MAX_RATE_WAIT: std::time::Duration = std::time::Duration::from_secs(300);

/// How long to wait before sending a rate-limited request again: its `Retry-After`, in seconds,
/// or `None` for any other answer, a wait past [`MAX_RATE_WAIT`], or after `refusals` reaches
/// [`MAX_RATE_RETRIES`].
fn rate_wait(response: &Response, refusals: u32) -> Option<std::time::Duration> {
    if response.status() != reqwest::StatusCode::TOO_MANY_REQUESTS || refusals >= MAX_RATE_RETRIES {
        return None;
    }
    let seconds = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(1)
        .max(1);
    let wait = std::time::Duration::from_secs(seconds);
    (wait <= MAX_RATE_WAIT).then_some(wait)
}

/// The byte offset at which line `line` of `body` starts, counted from 1, or its end.
fn line_start(body: &[u8], line: u64) -> usize {
    let Some(newline) = usize::try_from(line)
        .ok()
        .and_then(|line| line.checked_sub(2))
    else {
        return if line > 1 { body.len() } else { 0 };
    };
    body.iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'\n')
        .nth(newline)
        .map_or(body.len(), |(at, _)| at + 1)
}

/// The documents `body` holds before its line `line`, as the node counts them: blank lines are
/// none.
fn lines_before(body: &[u8], line: u64) -> u64 {
    body[..line_start(body, line)]
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .count() as u64
}

/// What the parts of a resumed stream added up to.
#[derive(Default)]
struct StreamTotals {
    written: u64,
    received: u64,
    batches: u64,
    errors: Vec<JsonValue>,
    suppressed: u64,
}

impl StreamTotals {
    /// Add one part's summary, its reasons' lines moved on by `offset` to count from the start
    /// of the body. A part refused at a line names it in `resume`, with the documents before it:
    /// those from there on are sent again, and the next part counts and reports them.
    fn add(&mut self, summary: &JsonValue, offset: u64, resume: Option<(u64, u64)>) {
        let count = |name: &str| summary[name].as_u64().unwrap_or(0);
        self.written += count("items_written");
        self.received += resume.map_or_else(|| count("lines_received"), |(_, before)| before);
        self.batches += count("batches");
        self.suppressed += count("suppressed_errors");
        for reason in summary["errors"].as_array().into_iter().flatten() {
            let line = reason
                .as_str()
                .and_then(|text| text.strip_prefix("line "))
                .and_then(|rest| rest.split_once(':'))
                .and_then(|(number, tail)| Some((number.parse::<u64>().ok()?, tail)));
            match line {
                Some((number, _)) if resume.is_some_and(|(resume, _)| number >= resume) => {}
                Some((number, tail)) => self.errors.push(JsonValue::String(format!(
                    "line {}:{tail}",
                    number + offset
                ))),
                None => self.errors.push(reason.clone()),
            }
        }
    }

    /// Put the totals into the last part's answer.
    fn write_into(self, answer: &mut JsonValue) {
        if let Some(object) = answer.as_object_mut() {
            let status = match (self.errors.is_empty() && self.suppressed == 0, self.written) {
                (true, _) => "ok",
                (false, 0) => "failed",
                (false, _) => "partial",
            };
            object.insert("status".into(), status.into());
            object.insert("items_written".into(), self.written.into());
            object.insert("lines_received".into(), self.received.into());
            object.insert("batches".into(), self.batches.into());
            object.insert("errors".into(), JsonValue::Array(self.errors));
            object.insert("suppressed_errors".into(), self.suppressed.into());
        }
    }

    /// `err`, with how far the stream got when it stopped it; as it is when that is nowhere.
    fn stopped(self, err: anyhow::Error, at: StreamStop) -> anyhow::Error {
        if at == StreamStop::Unwritten(1) {
            return err;
        }
        let mut summary = serde_json::json!({});
        self.write_into(&mut summary);
        summary["status"] = "refused".into();
        err.context(StreamStopped { summary, at })
    }
}

/// A key as a caller asks for one: `role` is `maintainer`, `writer` or `reader`, or
/// `provisioner` for a tenant's administrator.
#[derive(Debug, Clone, Default, Serialize)]
pub struct KeyRequest {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Exact index names, or prefixes ending in `*`. Omitted, the key reaches every index.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_indexes: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_overrides: Option<std::collections::BTreeMap<String, String>>,
    /// An RFC 3339 instant from which the key is refused. Omitted, it lasts until revoked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// The key's own rates; omitted, the node's defaults.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<RateLimits>,
}

/// Rates for a key or a tenant, as `[security.limits]` takes them. A meter left out is not set:
/// on a key the node's default applies, on a tenant there is no shared bucket. On a key, `0`
/// lifts a meter for that key alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls_per_minute: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_burst: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_documents_per_minute: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_burst: Option<u32>,
}

/// A change to a key, made in place; an omitted field keeps its value, and at least one is
/// named.
#[derive(Debug, Clone, Default, Serialize)]
pub struct KeyPatchRequest {
    /// The key's new list: names, prefixes ending in `*`, `@group`s.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_indexes: Option<Vec<String>>,
    /// Suspend the key (`true`) or resume it (`false`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    /// `Some(Some(instant))` sets an expiry, `Some(None)` removes it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Option<String>>,
    /// `Some(Some(limits))` replaces the key's rates, `Some(None)` returns it to the node's
    /// defaults.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<Option<RateLimits>>,
}

impl KeyPatchRequest {
    /// A patch of the key's indexes alone.
    pub fn indexes(allowed_indexes: &[String]) -> Self {
        Self {
            allowed_indexes: Some(allowed_indexes.to_vec()),
            ..Default::default()
        }
    }
}

/// A tenant's settings as a caller writes them; an omitted field keeps its value.
#[derive(Debug, Clone, Default, Serialize)]
pub struct TenantRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_indexes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_keys: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_indexes: Option<Vec<String>>,
    /// Indexes past the tenant's scope its keys may read; an empty list removes them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_shares: Option<Vec<String>>,
    /// Suspend every key of the tenant (`true`) or resume them (`false`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    /// The allowance the tenant's keys share; an empty one removes it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<RateLimits>,
}

/// A key as a listing describes it: never the key, never its digest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedKey {
    pub key_id: String,
    pub label: String,
    pub role: String,
    /// The key's scope as the node resolved it: `docs-*`, `all indexes`, `acme-* (tenant)`.
    pub indexes: String,
    /// The key is suspended.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    /// When the key stops working, in UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// The key's own rates; absent, the node's defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<RateLimits>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedKeysResponse {
    /// `0` before the first key is minted.
    pub revision: u64,
    pub keys: Vec<ManagedKey>,
}

/// A key just minted. `key` is a [`Credential`], so it is redacted wherever this is debug
/// printed and scrubbed when dropped.
#[derive(Debug)]
pub struct MintedKey {
    pub key: Credential,
    pub key_id: String,
    pub tenant: Option<String>,
    pub revision: u64,
}

impl<'de> Deserialize<'de> for MintedKey {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            key: String,
            key_id: String,
            #[serde(default)]
            tenant: Option<String>,
            revision: u64,
        }
        let mut wire = Wire::deserialize(deserializer)?;
        let key = Credential::parse(&wire.key).map_err(serde::de::Error::custom);
        wire.key.zeroize();
        Ok(Self {
            key: key?,
            key_id: wire.key_id,
            tenant: wire.tenant,
            revision: wire.revision,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TenantResponse {
    pub tenant: String,
    /// Whether the node manages this tenant's file; an unmanaged one is never changed.
    pub managed: bool,
    pub revision: Option<u64>,
    pub max_indexes: usize,
    pub max_bytes: u64,
    /// Most keys the tenant's file may hold; `0` is unlimited.
    #[serde(default)]
    pub max_keys: usize,
    pub allowed_indexes: Option<Vec<String>>,
    /// Indexes past the tenant's scope its keys read and never change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_shares: Option<Vec<String>>,
    /// The tenant is suspended: every key of it is refused.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    /// The allowance its keys share.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<RateLimits>,
    pub keys: Vec<ManagedKey>,
    /// The indexes the tenant owns; present when one tenant is read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub indexes: Vec<String>,
    /// What the tenant uses on the node that answered; present when one tenant is read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TenantUsage>,
}

/// A tenant's usage on one node: what `max_indexes` and `max_bytes` are checked against there.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TenantUsage {
    pub indexes: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TenantsResponse {
    pub tenants: Vec<TenantResponse>,
}

/// An index's owner, as an adoption or a release left it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexOwnerResponse {
    pub index: String,
    /// The owning tenant; `None` once released.
    pub tenant: Option<String>,
    /// The schema version that recorded it, the same on every node.
    pub version: u64,
    /// How many nodes hold it.
    pub nodes: usize,
    /// The index already had this owner; nothing was written.
    #[serde(default)]
    pub unchanged: bool,
}

/// One MCP text in full. What it carries beyond the templates is shown as the node sent it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpTextResponse {
    /// The template sent now.
    pub text: String,
    /// The compiled-in template, when `text` is an edit of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(flatten)]
    pub about: serde_json::Map<String, JsonValue>,
}

/// Which of Studio's files are sent with what they hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StudioContent {
    /// The changed ones, served or not, and beside them those that are as the node came with them.
    Changed,
    /// The ones the node came with.
    BuiltIn,
}

/// The files Studio is made of. What is not read here is shown as the node sent it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StudioFiles {
    pub revision: u64,
    /// Tells the files this node came with from another version's.
    pub fingerprint: String,
    /// The fingerprint of the files the changed ones were made over, where one is replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made_over: Option<String>,
    /// Whether the changed files are served. `None` where none is changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub served: Option<bool>,
    /// Why they are not: `upgraded`, `made_without_key` or `problem`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_not: Option<String>,
    /// The same in words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    pub files: Vec<StudioFile>,
    #[serde(flatten)]
    pub about: serde_json::Map<String, JsonValue>,
}

impl StudioFiles {
    /// The names of the changed ones.
    pub fn changed(&self) -> impl Iterator<Item = &str> {
        self.files
            .iter()
            .filter(|file| file.changed)
            .map(|file| file.name.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StudioFile {
    pub name: String,
    pub bytes: usize,
    /// Whether the node came with a file of this name.
    pub built_in: bool,
    pub changed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content: Option<StudioBody>,
}

impl StudioFile {
    /// What it holds, where it was asked for.
    pub fn body(&self) -> Result<Vec<u8>> {
        match &self.content {
            Some(StudioBody::Text(text)) => Ok(text.as_bytes().to_vec()),
            Some(StudioBody::Base64 { base64 }) => BASE64
                .decode(base64)
                .with_context(|| format!("'{}' did not arrive as base64", self.name)),
            None => bail!("the node did not send what '{}' holds", self.name),
        }
    }
}

/// What a file holds, in JSON: text as it is, anything else in base64.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum StudioBody {
    Text(String),
    Base64 { base64: String },
}

impl StudioBody {
    fn of(body: &[u8]) -> Self {
        match std::str::from_utf8(body) {
            Ok(text) => Self::Text(text.to_string()),
            Err(_) => Self::Base64 {
                base64: BASE64.encode(body),
            },
        }
    }
}

/// What an index answers over MCP to a call that does not say. `None` is not set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerShape {
    /// The fields a hit carries. On a named index only, never on `*`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Characters kept of each string in a hit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chars: Option<usize>,
    /// A line returned with the index's answers; empty for none where `*` has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Whether `describe_index` returns its operator and tokenizer hints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hints: Option<bool>,
}

/// One answer shape. What it carries beyond the settings is shown as the node sent it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnswerShapeResponse {
    /// The index, or `*`.
    pub index: String,
    /// 0 for one never set.
    pub revision: u64,
    pub shape: AnswerShape,
    /// The settings a call on the index gets, those of `*` included.
    pub in_effect: AnswerShape,
    #[serde(flatten)]
    pub about: serde_json::Map<String, JsonValue>,
}

/// A group of indexes, which a scope names `@group`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupResponse {
    pub group: String,
    /// Whether the node manages the file the group is in; an unmanaged one is never changed.
    pub managed: bool,
    pub revision: Option<u64>,
    /// As written: index names, prefixes and `@group`s.
    pub indexes: Vec<String>,
    /// What the group reaches, the groups it names expanded.
    pub reaches: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupsResponse {
    /// `0` before the first group is written.
    pub revision: u64,
    pub groups: Vec<GroupResponse>,
}

/// Everything but `status` is absent for an unauthenticated caller against a node with
/// `[security]` enabled — the health endpoint stays public so a load balancer can probe it,
/// but node identity and cluster shape need a key. Hence every field but `status` is
/// optional: an anonymous 200 must parse, not blow up on a missing `node_id`.
#[derive(Debug, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_shards: Option<usize>,
    pub cluster_name: Option<String>,
    /// Made when the cluster is first whole. Absent until then, and from a node older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster_id: Option<String>,
    pub cluster_enabled: Option<bool>,
    pub total_nodes: Option<usize>,
    pub connected_nodes: Option<usize>,
    /// The indexes this node cannot serve whole, because their files are damaged: those the key
    /// reaches. Empty from a node older than the field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub damaged_indexes: Vec<DamagedIndex>,
    /// The members of the cluster this node cannot work with yet, or is connected to and not in
    /// sync with, each with the reason. Empty from a node older than the field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes_not_ready: Vec<NodeNotReady>,
    /// Which parts of the answer are fallbacks rather than readings, and so why a node may be
    /// yellow. Empty on a healthy answer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded: Vec<String>,
    /// What else the node says, for a caller newer or older than this type.
    #[serde(flatten)]
    pub about: serde_json::Map<String, JsonValue>,
}

/// A member of the cluster a node cannot work with yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeNotReady {
    pub node_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_name: Option<String>,
    pub reason: String,
}

/// An index whose file is damaged on some of a node's shards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DamagedIndex {
    pub index: String,
    pub shards: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ListIndexesResponse {
    pub indexes: Vec<IndexInfo>,
    pub total_indexes: usize,
    pub total_shards: usize,
    pub node_id: String,
    /// What else the node says, for a caller newer or older than this type.
    #[serde(flatten)]
    pub about: serde_json::Map<String, JsonValue>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct IndexInfo {
    pub name: String,
    /// What the operator wrote down about the dataset, if anything.
    #[serde(default)]
    pub description: Option<String>,
    pub document_count: u64,
    /// Sizes arrive in bytes and are rendered in megabytes here.
    ///
    /// They used to arrive already rounded to whole megabytes, which the cluster listing then
    /// summed across nodes — losing up to a megabyte per node before anyone saw the number.
    #[serde(default)]
    pub index_size_bytes: Option<u64>,
    #[serde(default)]
    pub memory_bytes: Option<u64>,
    #[serde(default)]
    pub data_size_bytes: Option<u64>,
    #[serde(default)]
    pub total_size_bytes: Option<u64>,
    pub shard_count: usize,
    #[serde(default)]
    pub warm_shards: Option<usize>,
    #[serde(default)]
    pub field_count: Option<usize>,
    /// Every field, described. The listing used to carry names alone, which is why showing an
    /// index cost a second request per index just to learn the types.
    #[serde(default)]
    pub fields: Vec<JsonValue>,
    /// What else the node says, for a caller newer or older than this type.
    #[serde(flatten)]
    pub about: serde_json::Map<String, JsonValue>,
}

impl IndexInfo {
    /// Whole megabytes, rounded once, at the point of display.
    pub fn megabytes(bytes: Option<u64>) -> Option<u64> {
        bytes.map(|value| value / (1024 * 1024))
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct IndexConfigResponse {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub field_count: usize,
    #[serde(default)]
    pub fields: Vec<JsonValue>,
    /// The fields the index's ids are made of, joined with `|` in this order. Empty when the
    /// schema does not record them, as on a node from before it could.
    #[serde(default)]
    pub id_fields: Vec<String>,
    /// The fields an unqualified term searches, in priority order, as the index declares them.
    /// `None` when it declares none and the node's own choice applies.
    #[serde(default)]
    pub default_fields: Option<Vec<String>>,
    /// Raised by every change to the schema, and above a dropped index's when the name is
    /// reused. Defaulted, so an older node that does not send it still parses.
    #[serde(default)]
    pub version: u64,
    /// What else the node says, for a caller newer or older than this type.
    #[serde(flatten)]
    pub about: serde_json::Map<String, JsonValue>,
}

/// The readable part of a refusal body.
///
/// A node answers a refusal `{"error": ..., "details": ...}`, and for a client error the two carry
/// the same text — so printed raw, every refusal said everything twice. A body that is only those
/// two fields is shown as its message, once, with `details` added only when it says something
/// `error` does not. Anything else — a body carrying counts, such as a stream stopped part way, or
/// text that is not JSON — is shown whole, so nothing a caller could act on is dropped.
pub(crate) fn refusal_text(body: &str) -> String {
    let Ok(JsonValue::Object(fields)) = serde_json::from_str::<JsonValue>(body) else {
        return body.to_string();
    };
    if fields.keys().any(|key| key != "error" && key != "details") {
        return body.to_string();
    }
    let error = fields.get("error").and_then(JsonValue::as_str);
    let details = fields.get("details").and_then(JsonValue::as_str);
    match (error, details) {
        (Some(error), Some(details)) if !details.is_empty() && details != error => {
            format!("{error} ({details})")
        }
        (Some(message), _) | (None, Some(message)) => message.to_string(),
        (None, None) => body.to_string(),
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AdminMemoryResponse {
    pub process: ProcessMemoryStats,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process_after_purge: Option<ProcessMemoryStats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jemalloc: Option<JemallocStats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purge_result: Option<i32>,
    /// What else the node says, for a caller newer or older than this type.
    #[serde(flatten)]
    pub about: serde_json::Map<String, JsonValue>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProcessMemoryStats {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm_size_kb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm_rss_kb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rss_anon_kb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rss_file_kb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rss_shmem_kb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm_data_kb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm_swap_kb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JemallocStats {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allocated: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resident: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retained: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShardError {
    pub shard_id: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminIndexCommitResponse {
    pub index: String,
    pub shards_total: usize,
    pub shards_committed: usize,
    pub errors: Vec<ShardError>,
}

/// `#[serde(default)]` for the reason given on [`AdminWorkersResponse`]: the node may be a
/// different version than this client.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AdminIndexMergeResponse {
    pub index: String,
    pub shards_total: usize,
    /// Shards whose segments are now merging into one.
    pub shards_merging: usize,
    /// Shards with nothing to merge.
    pub shards_unchanged: usize,
    pub segments: usize,
    pub live_docs: u64,
    /// Deleted documents the merges drop.
    pub deleted_docs: u64,
    /// The merging shards' index files before the merge, in bytes.
    pub bytes_before: u64,
    pub errors: Vec<ShardError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminIndexEvictWriterResponse {
    pub index: String,
    pub shards_total: usize,
    pub writers_evicted: usize,
    pub writers_missing: usize,
    pub errors: Vec<ShardError>,
}

/// Every field is `#[serde(default)]` on purpose. This type is deserialized from a *node*,
/// which may be a different version than the client — a released client has to keep working
/// against a node that has added or renamed a field, and a missing counter is better
/// reported as zero than as a parse failure that hides the whole report.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AdminWorkersResponse {
    /// Pinned worker threads were requested and the platform could enumerate cores.
    pub pinning_requested: bool,
    /// Workers whose pin actually took. Zero alongside `pinning_requested` means every
    /// request was refused — macOS, or a cpuset excluding the target cores.
    pub pinned_workers: usize,
    /// `worker_count` was aligned to the core budget so a worker and the writer for the
    /// shard with the matching ordinal share a core.
    pub core_aligned: bool,
    pub worker_count: usize,
    pub workers: Vec<WorkerStatsResponse>,
    pub shards: Vec<ShardPlacementResponse>,
    pub dispatch: DispatchStatsResponse,
    /// What else the node says, for a caller newer or older than this type.
    #[serde(flatten)]
    pub about: serde_json::Map<String, JsonValue>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkerStatsResponse {
    pub id: usize,
    /// Core this worker was asked to pin to.
    pub target_core_id: Option<usize>,
    /// Core it is actually pinned to; absent when the pin was refused or never requested.
    pub core_id: Option<usize>,
    /// Jobs queued for this worker but not started.
    pub queue_depth: usize,
    pub queue_capacity: usize,
    /// Operations started and not yet answered. A deep `queue_depth` beside a low
    /// `in_flight` means the worker's concurrency limit is the constraint; the reverse means
    /// the shards are.
    pub in_flight: usize,
    pub in_flight_capacity: usize,
    pub jobs_completed: u64,
}

/// Where one shard sits in the worker pool.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ShardPlacementResponse {
    pub shard_id: String,
    /// `ordinal % worker_count` is the worker handling this shard's writes.
    pub ordinal: usize,
    /// False means the shard holds an ordinal but never started.
    pub serving: bool,
    pub target_core_id: Option<usize>,
    pub core_id: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DispatchStatsResponse {
    pub affine_sends: u64,
    pub affine_full_fallbacks: u64,
    pub round_robin_sends: u64,
    pub actor_mailbox_fallbacks: u64,
    /// What else the node says, for a caller newer or older than this type.
    #[serde(flatten)]
    pub about: serde_json::Map<String, JsonValue>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minted key arrives as a Credential: readable on purpose, redacted by accident.
    #[test]
    fn a_minted_key_is_a_credential_that_debug_never_prints() {
        let key = format!("cameo_v1_{}", "A".repeat(43));
        let minted: MintedKey = serde_json::from_value(serde_json::json!({
            "key": key, "key_id": "ab12cd34", "revision": 4
        }))
        .unwrap();
        assert_eq!(minted.key.expose(), key);
        assert_eq!(minted.tenant, None);
        assert_eq!(minted.revision, 4);
        assert!(!format!("{minted:?}").contains(&key));

        let malformed = serde_json::from_value::<MintedKey>(serde_json::json!({
            "key": "not-a-key", "key_id": "x", "revision": 1
        }));
        assert!(malformed.is_err());
    }

    /// The node's `/_admin/workers` payload, as the server serializes it today. Pinned here
    /// because the client and the node version independently: renaming a field on the server
    /// silently broke `cameodb admin workers` once already, and nothing noticed because the
    /// validation suite reads that endpoint with `curl`, not with this type.
    #[test]
    fn the_worker_report_parses_as_the_node_sends_it() {
        let body = serde_json::json!({
            "pinning_requested": true,
            "pinned_workers": 8,
            "core_aligned": true,
            "worker_count": 8,
            "workers": [
                {"id": 0, "target_core_id": 0, "core_id": 0, "queue_depth": 1,
                 "queue_capacity": 512, "jobs_completed": 42}
            ],
            "shards": [
                {"shard_id": "0d43c3c7-ef3f-4334-aef6-88a98375483a", "ordinal": 0,
                 "serving": true, "target_core_id": 0, "core_id": 0}
            ],
            "dispatch": {"affine_sends": 40, "affine_full_fallbacks": 0,
                         "round_robin_sends": 24, "actor_mailbox_fallbacks": 0}
        });

        let report: AdminWorkersResponse = serde_json::from_value(body).unwrap();
        assert!(report.pinning_requested);
        assert_eq!(report.pinned_workers, 8);
        assert_eq!(report.workers[0].core_id, Some(0));
        assert_eq!(report.shards[0].ordinal, 0);
        assert!(report.shards[0].serving);
        assert_eq!(report.dispatch.affine_sends, 40);
    }

    /// A node that has not pinned anything omits `core_id` entirely, and an older or newer
    /// node may omit fields this client knows about. Neither is a parse error.
    #[test]
    fn a_worker_report_from_a_different_node_version_still_parses() {
        let body = serde_json::json!({
            "worker_count": 2,
            "workers": [{"id": 0, "queue_depth": 0, "queue_capacity": 512,
                         "jobs_completed": 7}],
            "dispatch": {"round_robin_sends": 7}
        });

        let report: AdminWorkersResponse = serde_json::from_value(body).unwrap();
        assert_eq!(report.worker_count, 2);
        assert!(!report.pinning_requested, "absent means not requested");
        assert_eq!(report.workers[0].core_id, None, "absent means not pinned");
        assert!(report.shards.is_empty());
        assert_eq!(report.dispatch.round_robin_sends, 7);
    }

    /// 43 base64url characters, the shape `cameodb keygen` produces.
    const GOOD: &str = "cameo_v1_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    /// `main.rs` does this once at startup; reqwest panics on `Client::build` without it,
    /// so any test that constructs a client has to do the same.
    fn with_tls_provider() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let _ = rustls::crypto::ring::default_provider().install_default();
        });
    }

    fn keyed(url: &str) -> Result<CameoClient> {
        with_tls_provider();
        CameoClient::new_with_options(
            url,
            TlsTrust::default(),
            ClientAuth {
                credential: Some(Credential::parse(GOOD).unwrap()),
                allow_plaintext: false,
            },
        )
    }

    #[test]
    fn the_key_body_is_exactly_a_base64url_encoded_256_bit_value() {
        // If the server ever changes its key length, this is the assertion that catches
        // the client having been left behind.
        assert_eq!(KEY_BODY_LEN, 32usize.div_ceil(3) * 4 - 1);
        assert_eq!(GOOD.len(), KEY_PREFIX.len() + KEY_BODY_LEN);
    }

    #[test]
    fn a_well_formed_key_parses() {
        let credential = Credential::parse(GOOD).unwrap();
        assert_eq!(credential.key_id().len(), 8);
    }

    #[test]
    fn surrounding_whitespace_is_not_an_error() {
        // A key file written with a trailing newline, or pasted with one, is still a key.
        let from_file = Credential::parse(&format!("  {GOOD}\n")).unwrap();
        assert_eq!(
            from_file.key_id(),
            Credential::parse(GOOD).unwrap().key_id()
        );
    }

    #[test]
    fn anything_that_is_not_a_key_is_refused_before_it_is_sent() {
        for bad in [
            "",
            "   ",
            "hunter2",
            "cameo_v1_",
            "cameo_v1_tooshort",
            "cameodb_v2_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            // The right body under another prefix, or none.
            "cameodb_v1_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "cdb_v1_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            // 43 characters, but '+' and '/' are base64, not base64url.
            "cameo_v1_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA+/",
            // Padded, as standard base64 of 32 bytes would be.
            "cameo_v1_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            "3f8a1c2b-0000-4000-8000-000000000000",
        ] {
            assert!(
                Credential::parse(bad).is_err(),
                "should have been refused: {bad:?}"
            );
        }
    }

    #[test]
    fn the_message_for_a_malformed_key_says_what_a_key_looks_like() {
        let err = format!("{:#}", Credential::parse("hunter2").unwrap_err());
        assert!(err.contains("cameo_v1_"), "{err}");
        assert!(err.contains("keygen"), "{err}");
    }

    #[test]
    fn a_credential_never_prints_itself() {
        let credential = Credential::parse(GOOD).unwrap();
        let rendered = format!("{credential:?}");
        assert!(!rendered.contains(GOOD));
        assert!(!rendered.contains(&GOOD[KEY_PREFIX.len()..KEY_PREFIX.len() + 8]));
        assert!(rendered.contains(&credential.key_id()));
    }

    #[test]
    fn key_id_matches_the_servers_fingerprint_of_the_same_key() {
        // sha256("AAA…A"), the body, first four bytes — the same bytes the node logs as
        // key_id when it accepts this key. Fixed here so the two can never drift apart
        // silently.
        assert_eq!(Credential::parse(GOOD).unwrap().key_id().len(), 8);
        assert_eq!(
            Credential::parse(GOOD).unwrap().key_id(),
            Credential::parse(GOOD).unwrap().key_id()
        );
        assert_ne!(
            Credential::parse(GOOD).unwrap().key_id(),
            Credential::parse(&format!("{}B", &GOOD[..GOOD.len() - 1]))
                .unwrap()
                .key_id()
        );
    }

    #[test]
    fn loopback_is_recognised_in_every_form_it_is_written() {
        for url in [
            "http://localhost:9480",
            "http://LOCALHOST:9480",
            "http://127.0.0.1:9480",
            "http://127.9.9.9:9480",
            "http://[::1]:9480",
        ] {
            assert!(is_loopback(&Url::parse(url).unwrap()), "{url}");
        }
        for url in [
            "http://10.0.0.4:9480",
            "http://example.com:9480",
            "http://localhost.evil.example:9480",
        ] {
            assert!(!is_loopback(&Url::parse(url).unwrap()), "{url}");
        }
    }

    #[test]
    fn a_key_is_refused_over_plaintext_to_another_machine() {
        let err = CameoClient::new_with_options(
            "http://db.internal:9480",
            TlsTrust::default(),
            ClientAuth {
                credential: Some(Credential::parse(GOOD).unwrap()),
                allow_plaintext: false,
            },
        )
        .unwrap_err();
        let rendered = format!("{err:#}");
        assert!(rendered.contains("plaintext"), "{rendered}");
        assert!(rendered.contains("--allow-plaintext-key"), "{rendered}");
    }

    #[test]
    fn the_plaintext_refusal_lifts_for_loopback_https_and_explicit_consent() {
        assert!(keyed("http://localhost:9480").is_ok());
        assert!(keyed("https://db.internal:9480").is_ok());
        with_tls_provider();
        assert!(
            CameoClient::new_with_options(
                "http://db.internal:9480",
                TlsTrust::default(),
                ClientAuth {
                    credential: Some(Credential::parse(GOOD).unwrap()),
                    allow_plaintext: true,
                }
            )
            .is_ok()
        );
    }

    #[test]
    fn plaintext_without_a_key_is_not_this_guards_business() {
        // The refusal is about disclosing a credential, not about plaintext as such.
        with_tls_provider();
        assert!(
            CameoClient::new_with_options(
                "http://db.internal:9480",
                TlsTrust::default(),
                ClientAuth::default()
            )
            .is_ok()
        );
    }

    #[test]
    fn a_client_reports_its_key_by_fingerprint_only() {
        let client = keyed("http://localhost:9480").unwrap();
        assert_eq!(
            client.key_id(),
            Some(Credential::parse(GOOD).unwrap().key_id())
        );
        assert!(!format!("{client:?}").contains(GOOD));
    }

    #[test]
    fn the_hint_tells_each_side_which_end_to_fix() {
        with_tls_provider();
        let anonymous = CameoClient::new("http://localhost:9480").unwrap();
        let hint = anonymous.refusal_hint(reqwest::StatusCode::UNAUTHORIZED);
        assert!(hint.contains("--api-key-file"), "{hint}");

        let keyed = keyed("http://localhost:9480").unwrap();
        assert!(
            keyed
                .refusal_hint(reqwest::StatusCode::UNAUTHORIZED)
                .contains("keyring")
        );
        assert!(
            keyed
                .refusal_hint(reqwest::StatusCode::FORBIDDEN)
                .contains("allowed_indexes")
        );
        // A 500 is not an authentication problem and must not be dressed up as one.
        assert!(
            keyed
                .refusal_hint(reqwest::StatusCode::INTERNAL_SERVER_ERROR)
                .is_empty()
        );
    }

    #[test]
    fn an_origin_is_scheme_host_and_port() {
        assert_eq!(
            origin_of("http://localhost:9480/x"),
            "http://localhost:9480"
        );
        assert_ne!(
            origin_of("http://localhost:9480"),
            origin_of("http://localhost:9481")
        );
        assert_ne!(
            origin_of("http://localhost:9480"),
            origin_of("https://localhost:9480")
        );
    }

    #[test]
    fn an_anonymous_health_response_still_parses() {
        // What a node with [security] enabled returns to a caller with no key: the status
        // and nothing else. The client must render that, not fail on the missing fields.
        let bare: HealthResponse = serde_json::from_str(r#"{"status":"green"}"#).unwrap();
        assert_eq!(bare.status, "green");
        assert!(bare.node_id.is_none());
        assert!(bare.active_shards.is_none());
        let round_tripped = serde_json::to_string(&bare).unwrap();
        assert!(!round_tripped.contains("node_id"), "{round_tripped}");
        assert!(!round_tripped.contains("active_shards"), "{round_tripped}");

        let full: HealthResponse = serde_json::from_str(
            r#"{"status":"green","node_id":"n1","active_shards":4,"cluster_enabled":false}"#,
        )
        .unwrap();
        assert_eq!(full.node_id.as_deref(), Some("n1"));
        assert_eq!(full.active_shards, Some(4));
    }

    /// A node says more than this client knows of as soon as it is newer, and what is printed is
    /// what was read into the type: a field dropped here is one the operator never sees. That is
    /// how `cameodb health` showed a yellow node without the reason.
    #[test]
    fn what_a_node_says_beyond_the_type_is_kept() {
        fn kept<T: serde::de::DeserializeOwned + Serialize>(said: JsonValue) {
            let read: T = serde_json::from_value(said.clone()).expect("an answer");
            let shown = serde_json::to_value(&read).expect("json");
            for (key, value) in said.as_object().expect("an object") {
                assert_eq!(shown.get(key), Some(value), "{key} of {shown}");
            }
        }
        kept::<HealthResponse>(serde_json::json!({
            "status": "yellow", "node_id": "n1", "node_name": "one", "queue_depth": 3,
            "degraded": ["total_indexes"], "added_later": {"a": 1},
            "nodes_not_ready": [{"node_id": "n2", "reason": "it has not said"}],
        }));
        kept::<ListIndexesResponse>(serde_json::json!({
            "indexes": [], "total_indexes": 0, "total_shards": 1, "node_id": "n1",
            "node_name": "one", "took_ms": 2,
        }));
        kept::<IndexInfo>(serde_json::json!({
            "name": "books", "document_count": 1, "shard_count": 1, "tenant": "acme",
            "default_fields": ["title"], "default_fields_truncated": true,
        }));
        kept::<IndexConfigResponse>(serde_json::json!({
            "name": "books", "version": 2, "thumbprint": "00ff", "routing_field_name": "id",
        }));
        kept::<AdminMemoryResponse>(serde_json::json!({
            "process": {}, "indexes": {"cache_bytes": 1},
        }));
        kept::<AdminWorkersResponse>(serde_json::json!({
            "worker_count": 1, "broadcasts": {"sent": 1, "nodes_failed": 0},
        }));
        kept::<DispatchStatsResponse>(serde_json::json!({
            "affine_sends": 1, "abandoned": 2, "refused_at_admission": 3, "jobs_dropped": 0,
        }));
    }

    #[test]
    fn a_key_file_is_read_and_a_multi_line_one_is_refused() {
        let dir = std::env::temp_dir().join(format!("cameodb-key-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let good = dir.join("good.key");
        std::fs::write(&good, format!("{GOOD}\n")).unwrap();
        assert_eq!(
            Credential::from_file(&good).unwrap().key_id(),
            Credential::parse(GOOD).unwrap().key_id()
        );

        let two = dir.join("two.key");
        std::fs::write(&two, format!("{GOOD}\n{GOOD}\n")).unwrap();
        let err = format!("{:#}", Credential::from_file(&two).unwrap_err());
        assert!(err.contains("one key and nothing else"), "{err}");

        let missing = dir.join("absent.key");
        assert!(Credential::from_file(&missing).is_err());

        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod key_id_digest_tests {
    use super::Credential;

    /// A `key_id` is the first four bytes of SHA-256 over the key's 43-character body — not its
    /// `cameo_v1_` prefix — in hex, and a server stores the whole digest in its configuration
    /// as `sha256:<hex>`. Both are on-disk contracts: if
    /// what the hash produces ever changes, every deployed key stops matching its stored digest,
    /// and no round-trip test can see it because both sides move together. Pinned against a
    /// value computed outside this codebase:
    ///
    /// ```text
    /// printf 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA' | shasum -a 256
    /// 0f007385b6f9d4b7eeb2748605afe1a984a0a3bfa3f014d09e2a784ce9e5cd1a
    /// ```
    #[test]
    fn a_key_id_is_the_sha256_prefix_and_does_not_move_with_the_hash_crate() {
        let credential = Credential::parse(&format!("cameo_v1_{}", "A".repeat(43)))
            .expect("a well-formed key parses");
        assert_eq!(credential.key_id(), "0f007385");
    }
}

#[cfg(test)]
mod http_failure_tests {
    use super::{HttpFailure, failure_status, refusal_text};

    /// The whole point of the type is that it changes nothing a reader sees. `Display` is the
    /// message the call site wrote, and because the status rides *in* the error rather than as
    /// a `context` layer above it, `{:?}` prints no extra "Caused by" line either — so the CLI
    /// and every `eprintln!` in the tree keep their exact output.
    #[test]
    fn a_status_failure_prints_as_the_bare_message() {
        let err: anyhow::Error = HttpFailure::new(
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
            "Search failed: 503 Service Unavailable - Too many concurrent requests".to_string(),
        )
        .into();

        let expected = "Search failed: 503 Service Unavailable - Too many concurrent requests";
        assert_eq!(format!("{err}"), expected);
        // `{:#}` joins the chain with ": ". A one-deep chain has nothing to join.
        assert_eq!(format!("{err:#}"), expected);
    }

    /// And the point of carrying it at all: a caller can tell a node that shed load from a node
    /// that abandoned the request, without reading either out of prose.
    #[test]
    fn the_status_survives_as_a_number() {
        let shed: anyhow::Error =
            HttpFailure::new(reqwest::StatusCode::SERVICE_UNAVAILABLE, String::new()).into();
        let abandoned: anyhow::Error =
            HttpFailure::new(reqwest::StatusCode::REQUEST_TIMEOUT, String::new()).into();

        assert_eq!(failure_status(&shed), Some(503));
        assert_eq!(failure_status(&abandoned), Some(408));
    }

    /// A failure that never became a response has no status, and must not be reported as one.
    /// A refused connection counted as a shed request would turn a dead node into a busy one.
    #[test]
    fn a_transport_failure_has_no_status() {
        let err = anyhow::anyhow!("connection refused");
        assert_eq!(failure_status(&err), None);
    }

    /// A refusal is shown once, not as its message twice.
    ///
    /// The node answers a client error with the same text under `error` and `details`, and the
    /// raw body made `search ... sort publication_date:desc` print "cannot sort by
    /// 'publication_date' …" twice in one line.
    #[test]
    fn a_refusal_says_its_message_once() {
        let same = r#"{"error":"cannot sort by 'when'","details":"cannot sort by 'when'"}"#;
        assert_eq!(refusal_text(same), "cannot sort by 'when'");

        let different = r#"{"error":"Invalid request","details":"limit must be positive"}"#;
        assert_eq!(
            refusal_text(different),
            "Invalid request (limit must be positive)"
        );

        // A masked server error carries no details.
        assert_eq!(
            refusal_text(r#"{"error":"Internal server error"}"#),
            "Internal server error"
        );

        // Counts a caller can act on are kept, and so is anything that is not JSON.
        let counted = r#"{"error":"too many requests","items_written":1200,"lines_received":1300}"#;
        assert_eq!(refusal_text(counted), counted);
        assert_eq!(
            refusal_text("Too many concurrent requests"),
            "Too many concurrent requests"
        );
    }
}

#[cfg(test)]
pub(crate) mod rate_retry_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A node that answers each request with the next of `answers` — status, extra headers, body
    /// — and keeps every request body it received.
    pub(crate) async fn canned(
        answers: Vec<(u16, &'static str, String)>,
    ) -> (String, Arc<Mutex<Vec<Vec<u8>>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let received: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
        let kept = Arc::clone(&received);
        tokio::spawn(async move {
            for (status, headers, body) in answers {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut chunk = [0u8; 4096];
                // Headers, then a Content-Length body.
                let (head_end, length) = loop {
                    let n = socket.read(&mut chunk).await.unwrap();
                    request.extend_from_slice(&chunk[..n]);
                    if let Some(at) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&request[..at]).to_lowercase();
                        let length = head
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .map_or(0, |n| n.trim().parse::<usize>().unwrap());
                        break (at + 4, length);
                    }
                };
                while request.len() < head_end + length {
                    let n = socket.read(&mut chunk).await.unwrap();
                    request.extend_from_slice(&chunk[..n]);
                }
                kept.lock().unwrap().push(request[head_end..].to_vec());
                let reply = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n{headers}\
                     content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (url, received)
    }

    pub(crate) fn client(url: &str) -> CameoClient {
        let _ = rustls::crypto::ring::default_provider().install_default();
        CameoClient::new(url).unwrap()
    }

    /// R12: a request refused `429` is sent again after its `Retry-After`, the same request.
    #[tokio::test]
    async fn a_429_is_waited_out_and_sent_again() {
        let keys = r#"{"revision": 3, "keys": []}"#.to_string();
        let (url, received) = canned(vec![
            (
                429,
                "retry-after: 1\r\n",
                r#"{"error":"Too Many Requests"}"#.to_string(),
            ),
            (200, "", keys),
        ])
        .await;
        let started = std::time::Instant::now();
        let listed = client(&url).list_keys().await.unwrap();
        assert_eq!(listed.revision, 3);
        assert_eq!(received.lock().unwrap().len(), 2);
        assert!(started.elapsed() >= std::time::Duration::from_secs(1));
    }

    /// A wait past [`MAX_RATE_WAIT`] is not waited out: the `429` is the answer.
    #[tokio::test]
    async fn a_429_asking_too_long_a_wait_is_returned() {
        let (url, received) = canned(vec![(
            429,
            "retry-after: 86400\r\n",
            r#"{"error":"Too Many Requests"}"#.to_string(),
        )])
        .await;
        let err = client(&url).list_keys().await.unwrap_err();
        assert_eq!(failure_status(&err), Some(429));
        assert_eq!(received.lock().unwrap().len(), 1);
    }

    /// R12: a stream refused part-way is resumed from `resume_from_line`, only the unwritten
    /// lines sent again; the answer adds up both parts, its reasons counted from the start of
    /// the body, and a reason for a line sent again is reported once.
    #[tokio::test]
    async fn a_stream_refused_part_way_resumes_from_its_line() {
        let refused = serde_json::json!({
            "status": "refused", "items_written": 1, "resume_from_line": 3,
            "lines_received": 5, "batches": 1,
            "errors": ["line 2: bad json", "line 4: reported again"], "suppressed_errors": 0
        });
        let finished = serde_json::json!({
            "status": "ok", "items_written": 2, "lines_received": 3, "batches": 2,
            "errors": ["line 2: reported again"], "suppressed_errors": 0
        });
        let (url, received) = canned(vec![
            (429, "retry-after: 1\r\n", refused.to_string()),
            (200, "", finished.to_string()),
        ])
        .await;
        let body = b"{\"a\":1}\nnot json\n{\"a\":3}\n{\"a\":4\n{\"a\":5}\n".to_vec();
        let answer = client(&url)
            .stream_index_ndjson("docs", body)
            .await
            .unwrap();
        let received = received.lock().unwrap();
        assert_eq!(received.len(), 2);
        assert_eq!(received[1], b"{\"a\":3}\n{\"a\":4\n{\"a\":5}\n");
        assert_eq!(answer["items_written"], 3);
        assert_eq!(answer["lines_received"], 5);
        assert_eq!(answer["batches"], 3);
        assert_eq!(answer["status"], "partial");
        assert_eq!(
            answer["errors"],
            serde_json::json!(["line 2: bad json", "line 4: reported again"])
        );
    }

    /// A stream given up on after a part of it was written reports the whole body: what every
    /// part wrote, and where the body's unwritten part starts, counted from its start — not the
    /// last part's figures, which leave out what the earlier parts wrote.
    #[tokio::test]
    async fn a_stream_given_up_on_part_way_reports_the_whole_body() {
        let first = serde_json::json!({
            "status": "refused", "items_written": 2, "resume_from_line": 3,
            "errors": [], "suppressed_errors": 0
        });
        let second = serde_json::json!({
            "status": "refused", "items_written": 1, "resume_from_line": 2,
            "errors": ["line 1: bad json"], "suppressed_errors": 0
        });
        let (url, received) = canned(vec![
            (429, "retry-after: 1\r\n", first.to_string()),
            (429, "retry-after: 86400\r\n", second.to_string()),
        ])
        .await;
        let body = b"{\"a\":1}\n{\"a\":2}\nnot json\n{\"a\":4}\n{\"a\":5}\n".to_vec();
        let err = client(&url)
            .stream_index_ndjson("docs", body)
            .await
            .unwrap_err();
        assert_eq!(received.lock().unwrap().len(), 2);
        assert_eq!(failure_status(&err), Some(429));
        let stopped = stream_stopped(&err).unwrap();
        assert_eq!(stopped.at, StreamStop::Unwritten(4));
        assert_eq!(stopped.summary["items_written"], 3);
        assert_eq!(stopped.summary["lines_received"], 3);
        assert_eq!(
            stopped.summary["errors"],
            serde_json::json!(["line 3: bad json"])
        );
        assert!(
            err.to_string()
                .contains("nothing from line 4 of its body on"),
            "{err}"
        );
    }

    /// Whatever ends a stream after a part of it was written, that part stays counted, and the
    /// failure says from which line nothing was written, or nothing is known.
    #[tokio::test]
    async fn a_stream_that_fails_after_a_resume_keeps_what_was_written() {
        let refused = serde_json::json!({
            "status": "refused", "items_written": 2, "resume_from_line": 3, "batches": 1,
            "errors": [], "suppressed_errors": 0
        });
        let over_size = serde_json::json!({
            "error": "too large", "items_written": 1, "resume_from_line": 2, "batches": 1,
            "errors": [], "suppressed_errors": 0
        });
        for (second, status, at, written) in [
            (
                Some((403, r#"{"error":"suspended"}"#.to_string())),
                Some(403),
                StreamStop::Unwritten(3),
                2,
            ),
            (
                Some((413, over_size.to_string())),
                Some(413),
                StreamStop::Unwritten(4),
                3,
            ),
            (
                Some((500, r#"{"error":"Internal server error"}"#.to_string())),
                Some(500),
                StreamStop::Unconfirmed(3),
                2,
            ),
            (
                Some((200, "not json".to_string())),
                None,
                StreamStop::Unconfirmed(3),
                2,
            ),
            // The node gone by the second part.
            (None, None, StreamStop::Unwritten(3), 2),
        ] {
            let mut answers = vec![(429, "retry-after: 1\r\n", refused.to_string())];
            answers.extend(second.map(|(status, body)| (status, "", body)));
            let (url, _) = canned(answers).await;
            let body = b"{\"a\":1}\n{\"a\":2}\n{\"a\":3}\n{\"a\":4}\n".to_vec();
            let err = client(&url)
                .stream_index_ndjson("docs", body)
                .await
                .unwrap_err();
            assert_eq!(failure_status(&err), status, "{err:#}");
            let stopped = stream_stopped(&err).unwrap_or_else(|| panic!("{err:#}"));
            assert_eq!(stopped.at, at, "{err:#}");
            assert_eq!(stopped.summary["items_written"], written, "{err:#}");
        }
    }

    /// Refused before anything was taken, there is nothing to report but the refusal.
    #[tokio::test]
    async fn a_stream_refused_whole_says_only_why() {
        let (url, _) = canned(vec![(403, "", r#"{"error":"suspended"}"#.to_string())]).await;
        let err = client(&url)
            .stream_index_ndjson("docs", b"{\"a\":1}\n".to_vec())
            .await
            .unwrap_err();
        assert!(stream_stopped(&err).is_none());
        assert!(err.to_string().contains("403"), "{err}");
    }

    /// A delete by query waits out a `429` as every other request does, and still hands back the
    /// `409` its caller decides on; a client told not to wait gets the `429`.
    #[tokio::test]
    async fn a_delete_by_query_waits_out_a_429() {
        let limited = || (429, "retry-after: 1\r\n", r#"{"error":"slow"}"#.to_string());
        let too_many = r#"{"code":"delete_limit_exceeded","matched":7}"#.to_string();
        let options = DeleteByQueryOptions::default();
        let (url, received) = canned(vec![limited(), (409, "", too_many)]).await;
        let answer = client(&url)
            .delete_by_query("docs", "a:1", &options)
            .await
            .unwrap();
        assert_eq!(answer["matched"], 7);
        assert_eq!(received.lock().unwrap().len(), 2);

        let (url, received) = canned(vec![limited()]).await;
        let err = client(&url)
            .without_rate_waits()
            .delete_by_query("docs", "a:1", &options)
            .await
            .unwrap_err();
        assert_eq!(failure_status(&err), Some(429));
        assert_eq!(received.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_line_starts_past_the_ones_before_it() {
        let body = b"a\nbb\n\nccc";
        assert_eq!(line_start(body, 1), 0);
        assert_eq!(line_start(body, 2), 2);
        assert_eq!(line_start(body, 4), 6);
        assert_eq!(line_start(body, 9), body.len());
        // The third line is blank, and no document.
        assert_eq!(lines_before(body, 1), 0);
        assert_eq!(lines_before(body, 4), 2);
        assert_eq!(lines_before(body, 9), 3);
    }
}
