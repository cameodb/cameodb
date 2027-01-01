#[cfg(target_os = "linux")]
#[global_allocator]
static ALLOC: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

use anyhow::{Context, Result};
use kameo::actor::Spawn;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;

mod admin;
mod answer_shapes;
mod audit;
mod auth;
mod authz;
mod cluster_coordinator;
mod cluster_state;
mod cluster_state_machine;
mod compact;
mod config;
mod data_lock;
mod distributed;
mod http_server;
mod key_watch;
mod logging;
mod mcp;
mod migrate;
mod node;
mod oauth;
#[cfg(unix)]
mod open_files;
mod posture;
mod query;
mod ratelimit;
mod remote_peer_pool;
#[cfg(windows)]
mod service;
mod state;
mod studio_files;
mod swarm;
mod system_store;
mod tenants;

use cluster_coordinator::{
    ClusterCoordinator, GetStatus, InitSwarm, ShutdownSwarm, SubscribeTopology,
};
use cluster_state::ClusterStateStore;
use config::CameoDbConfig;
use distributed::DistributedCluster;
use http_server::create_router;
use node::{
    NodeConfig, NodeOrchestrator, RouterActor, ShardAffineConfig, StreamingSearchConfig,
    UpdateTopology, orchestrator_remote_name,
};
use remote_peer_pool::RemotePeerPool;
use state::AppState;

/// Maximum time to wait for HTTP server to drain connections.
const HTTP_DRAIN_TIMEOUT_SECS: u64 = 10;

/// Maximum time to wait for all shards to shutdown.
const SHARD_SHUTDOWN_TIMEOUT_SECS: u64 = 60;

/// Maximum time to wait for MCP sessions to close.
const MCP_SHUTDOWN_TIMEOUT_SECS: u64 = 5;

/// Maximum time to wait for coordinator swarm shutdown.
const COORDINATOR_SHUTDOWN_TIMEOUT_SECS: u64 = 10;

/// Maximum time to wait for in-flight reads before abandoning the read pool's threads.
const READ_RUNTIME_SHUTDOWN_TIMEOUT_SECS: u64 = 10;

/// Emergency shutdown timeout: forces process exit if total shutdown exceeds this time.
/// Prevents indefinite hangs from stuck resources. What stops the node from outside has to wait
/// longer: `cameodb.service`, the Homebrew formula and the compose files, which a test compares
/// with this.
const EMERGENCY_SHUTDOWN_TIMEOUT_SECS: u64 = 120;

/// Ends the process once a shutdown has begun and either a second signal arrives or the
/// shutdown outlasts [`EMERGENCY_SHUTDOWN_TIMEOUT_SECS`].
///
/// Both used to be checked inline, and neither could fire: the second signal's check ran only
/// inside the wait for the first, so "press Ctrl+C again to force" did nothing once a handler
/// had replaced the default one, and the deadline was checked between phases whose own
/// timeouts sum to less than it, so a phase that hung outside its timeout hung the process.
fn spawn_shutdown_watchdog(
    second_signal: impl std::future::Future<Output = &'static str> + Send + 'static,
) {
    tokio::spawn(async move {
        tokio::select! {
            signal = second_signal => {
                tracing::warn!("Second {signal} received, forcing immediate exit");
                eprintln!("Second {signal} received, forcing immediate exit");
            }
            _ = tokio::time::sleep(Duration::from_secs(EMERGENCY_SHUTDOWN_TIMEOUT_SECS)) => {
                tracing::error!(
                    "EMERGENCY: Shutdown exceeded {}s - forcing exit",
                    EMERGENCY_SHUTDOWN_TIMEOUT_SECS
                );
                eprintln!(
                    "Shutdown exceeded {}s - forcing exit",
                    EMERGENCY_SHUTDOWN_TIMEOUT_SECS
                );
            }
        }
        std::process::exit(1);
    });
}

/// Install the process-level rustls crypto provider.
///
/// Must run before any TLS is used, on both the server and client paths. rustls 0.23
/// refuses to choose for itself when more than one provider feature is active in the
/// dependency graph, and this binary links libp2p-quic (ring) alongside axum-server and
/// reqwest; leaving the choice implicit is what made every HTTPS startup panic. `ring`
/// is chosen over `aws-lc-rs` because it needs no C toolchain, which keeps the musl and
/// Windows cross-builds simple.
fn install_crypto_provider() {
    // An error means another call won the race and a provider is already installed,
    // which is the desired end state either way.
    let _ = rustls::crypto::ring::default_provider().install_default();
}

fn main() -> Result<()> {
    install_crypto_provider();
    let args: Vec<String> = std::env::args().collect();

    // Windows starts a service by running this command line and waiting for the process to
    // hand its main thread to the service manager: before anything else, and before the node's
    // runtime exists. The service then runs the node on a thread of its own.
    #[cfg(windows)]
    if args.get(1).map(String::as_str) == Some("service") {
        return service::run(&args[0], &args[2..]);
    }

    // Before the runtime, which opens files of its own: the node, and `compact` and `migrate`,
    // keep several open for every index.
    #[cfg(unix)]
    open_files::raise();

    runtime()?.block_on(run(args))
}

/// The node's async runtime: what `#[tokio::main]` built, here so the Windows service can build
/// its own on the thread it is given.
fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
}

/// How long after a registration that failed the next one is tried.
const REGISTER_AGAIN_AFTER: Duration = Duration::from_secs(1);

/// Register `actor` under the `name` that peers look it up by.
///
/// One that fails, as with several peers that do not answer, leaves nothing for a peer to find: the
/// node would serve its own clients and be asked by no other until it was started again. So it is
/// tried until it succeeds; the start waits for the first try alone.
async fn register_for_peers<A>(actor: &kameo::actor::ActorRef<A>, name: String)
where
    A: kameo::Actor + kameo::remote::RemoteActor,
{
    let Err(error) = actor.register(name.clone()).await else {
        tracing::info!(%name, "Registered for remote access");
        return;
    };
    tracing::warn!(%name, %error, "Failed to register for remote access; trying again until it succeeds");
    let actor = actor.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(REGISTER_AGAIN_AFTER).await;
            match actor.register(name.clone()).await {
                Ok(()) => break tracing::info!(%name, "Registered for remote access"),
                Err(error) => tracing::debug!(%name, %error, "Not registered yet"),
            }
        }
    });
}

/// Whether the bundled client answers this first argument: the word `client`, or one of the
/// client's own commands, each of which runs without that word too.
fn is_client_command(word: &str) -> bool {
    word == "client" || client::command_names().iter().any(|name| name == word)
}

/// Everything `cameodb` does from its command line: a subcommand, or the node itself.
async fn run(args: Vec<String>) -> Result<()> {
    // Subcommands are dispatched on the first argument only. Matching anywhere in the
    // argument list would let a server flag's *value* — `--node-label search`, say — hijack
    // the process into client mode.
    let subcommand = args.get(1).map(String::as_str).unwrap_or_default();
    let interactive_requested = args
        .iter()
        .skip(1)
        .any(|arg| arg == "-i" || arg == "--interactive");

    if interactive_requested || is_client_command(subcommand) {
        return client::run_cli().await;
    }

    if args
        .iter()
        .skip(1)
        .any(|arg| arg == "--version" || arg == "-V")
    {
        // A fault-injection build says so, here and nowhere else it could be missed. It carries
        // panic seams a shipped binary does not — an unauthenticated `/__fault/panic` among them
        // — so anything that validates or ships a binary has to be able to tell the two apart,
        // and the compiled-in strings cannot be relied on for it: the trap constants are only
        // ever compared against, and at `opt-level = 3` the comparison becomes immediates with
        // no literal left in the binary to find. This marker is a declaration rather than a
        // side effect, and `a_fault_injection_build_says_so_in_its_version` in
        // `panic_isolation.rs` fails if it ever stops being printed.
        print!("cameodb {}", env!("CARGO_PKG_VERSION"));
        if cfg!(feature = "fault-injection") {
            print!(" +fault-injection");
        }
        println!();
        return Ok(());
    }

    // Asked of a subcommand, `--help` is answered by it, not by the node's help further down,
    // which is reached only when nothing earlier has taken the arguments.
    let wants_help = args
        .iter()
        .skip(2)
        .any(|arg| arg == "--help" || arg == "-h");

    if subcommand == "generate-config" {
        if wants_help {
            println!(
                "cameodb generate-config — print a sample configuration file\n\n\
                 Usage:\n  \
                 cameodb generate-config [--profile <local|internal|external>] > cameodb.toml\n\n\
                 Options:\n  \
                 --profile <NAME>   Who can reach the node (default: local, this machine only).\n  \
                 \u{20}                  internal is a trusted network: every interface, with an API\n  \
                 \u{20}                  key and rate limits. external is an untrusted one: TLS and an\n  \
                 \u{20}                  audit trail too, and no /_admin/* routes\n  \
                 -h, --help         Show this message\n\n\
                 Every setting, at its default, as TOML, with what the profile requires filled in.\n\
                 The files it needs, a key's digest or a certificate, are listed at the top. Check\n\
                 the result with `cameodb check-config -c <PATH>`."
            );
            return Ok(());
        }
        let mut profile = posture::Profile::Local;
        let mut rest = args.into_iter().skip(2);
        while let Some(arg) = rest.next() {
            let value = match arg.split_once('=') {
                Some(("--profile", value)) => value.to_string(),
                None if arg == "--profile" => rest
                    .next()
                    .context("--profile needs a value: local, internal or external")?,
                _ => {
                    anyhow::bail!("unknown argument '{arg}'; see `cameodb generate-config --help`")
                }
            };
            profile = posture::Profile::parse(&value).map_err(anyhow::Error::msg)?;
        }
        print!("{}", CameoDbConfig::generate_sample_config(profile)?);
        return Ok(());
    }

    // Mints a key and prints the configuration that accepts it. Needs no config file and no
    // running node — it is a hashing utility, not a server operation.
    if subcommand == "keygen" {
        return auth::run_keygen(args.into_iter().skip(2));
    }

    #[cfg(not(windows))]
    if subcommand == "service" {
        anyhow::bail!(
            "`cameodb service` is for Windows, where it runs the node as a service; on Linux \
             the packages install a systemd unit, cameodb.service, and on macOS Homebrew runs it: \
             `brew services start cameodb`"
        );
    }

    // Removes a data directory's owner record left by a process that is gone.
    if subcommand == "unlock" {
        return data_lock::run_unlock(args.into_iter().skip(2));
    }

    // Offline: it claims the data directories as the node does, so it refuses to run against a
    // node that holds them.
    if subcommand == "compact" {
        return compact::run(args.into_iter().skip(2)).await;
    }

    // Offline too, under the same claim: the upgrade a node would make on its first start.
    if subcommand == "migrate" {
        return migrate::run(args.into_iter().skip(2));
    }

    // Posture check without starting the node: the manual equivalent of a CI gate, so a
    // config can be verified before it is deployed rather than by watching a server boot.
    if subcommand == "check-config" {
        if wants_help {
            println!(
                "cameodb check-config — report the security posture of a config, without starting\n\
                 the node\n\n\
                 Usage:\n  \
                 cameodb check-config [-c <PATH>] [--allow-unauthenticated] [OPTIONS]\n\n\
                 Options:\n  \
                 -c, --config <PATH>        The config file to check; without it, the one the node\n  \
                 \u{20}                          would load\n  \
                 --allow-unauthenticated    Accept a network-reachable node with no authentication,\n  \
                 \u{20}                          which otherwise fails the check\n  \
                 -h, --help                 Show this message\n\n\
                 Any node option (see `cameodb --help`) is applied over the file, as at startup.\n\
                 Prints the resolved limits and a pass/fail matrix; exits non-zero if a check fails."
            );
            return Ok(());
        }
        // Logs to stderr, so the matrix on stdout stays parseable. Without a subscriber the
        // things this command exists to surface — which file was loaded, unknown settings,
        // a world-writable key file — were being discarded.
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .init();

        // Taken off the arguments before the override parser sees them, which rejects a flag
        // it does not know. The acceptance lives on the *invocation* and not in the config:
        // whether an operator has decided to run a node open is a property of this deployment,
        // and putting it in the file would mean a second setting restating what `profile`
        // already declares — and a node that stops booting when it is absent.
        let mut allow_unauthenticated = false;
        let args: Vec<String> = args
            .into_iter()
            .skip(2)
            .filter(|arg| {
                if arg == "--allow-unauthenticated" {
                    allow_unauthenticated = true;
                    false
                } else {
                    true
                }
            })
            .collect();
        let cli_overrides = config::CliOverrides::parse(args)?;
        let cameodb_config = CameoDbConfig::load_unvalidated(&cli_overrides)?;

        // The resolved size limits, because most of them are derived rather than written: an
        // operator reading the file cannot tell what the node will actually enforce.
        //
        // The timeout says which of the two it is. A resolved number alone cannot be checked
        // against the file — that is how a node ran 60s while three shipped example configs
        // said 30 and nothing anywhere disagreed.
        let timeout_source = if cameodb_config.network.http.request_timeout_secs.is_some() {
            "set"
        } else {
            "derived"
        };
        println!(
            "Limits: record {}MB, HTTP body {}MB, remote msg {}MB, MCP response {}MB, \
             timeout {}s ({timeout_source}), memory budget {}MB",
            cameodb_config.limits.max_record_size_mb,
            cameodb_config.effective_max_body_size_mb(),
            cameodb_config.effective_remote_message_size_bytes() / (1024 * 1024),
            cameodb_config.effective_max_response_bytes() / (1024 * 1024),
            cameodb_config.effective_request_timeout_secs(),
            cameodb_config.limits.total_memory_limit_mb,
        );

        // The MCP transport, because two of these are surfaces rather than sizes: whether the
        // endpoint is mounted at all, and whether the superseded transport is reachable. The
        // idle timeout is here because it is the number an operator looks for after an agent
        // was answered `404` on a session it thought it still had, and reading it out of the
        // file does not say whether `[mcp]` was parsed or defaulted.
        let mcp = &cameodb_config.mcp;
        if mcp.enabled {
            println!(
                "MCP: enabled, session idle {}s, {} sessions max, SSE keep-alive {}s, \
                 legacy HTTP+SSE {}",
                mcp.session_idle_timeout_secs,
                mcp.max_sessions,
                mcp.sse_keepalive_secs,
                if mcp.legacy_sse_enabled {
                    "mounted"
                } else {
                    "not mounted"
                },
            );
        } else {
            println!("MCP: disabled, /mcp is not mounted");
        }
        let pages = cameodb_config.pages();
        for (page, path, served) in [
            ("Studio", "/studio/", pages.studio),
            ("Console", "/console/", pages.console),
        ] {
            if served {
                println!("{page}: served at {path}");
            } else {
                println!("{page}: not served");
            }
        }
        // Outside the branch: they hold for every schema declared, whether /mcp is mounted or not.
        println!(
            "Descriptions: index up to {} characters, field up to {}",
            mcp.max_index_description_chars, mcp.max_field_description_chars,
        );

        // Said, and no reason to fail: the node starts on such a file and runs as it did.
        if let Some(ignored) = cameodb_config.ignored_settings_report() {
            print!("\n{ignored}\n");
        }

        // Render the matrix before deciding, so a failure arrives with the context of
        // everything that passed rather than as a single line.
        let (warnings, unauthenticated_off_box) = match posture::evaluate(&cameodb_config) {
            Ok(posture) => (
                {
                    print!("{}", posture.render());
                    posture.warnings().count()
                },
                posture.unauthenticated_off_box(),
            ),
            Err(e) => {
                eprintln!("Result: FAILED\n{}", e);
                std::process::exit(1);
            }
        };

        if let Err(e) = cameodb_config.validate() {
            eprintln!("\nResult: FAILED\n{}", e);
            std::process::exit(1);
        }

        // One warning fails the check rather than being counted with the rest, and the node
        // still starts on it. `[security] enabled` defaults to false, so this state is reached
        // by omitting a setting rather than by writing one — a config nobody read can be in it,
        // and "OK, 3 warnings" was the same answer for a locked-down node and a wide-open one.
        // Refusing the boot instead would stop a deployment that had been running this way for
        // a value it never wrote, so the gate belongs here, where a deploy step reads it.
        if unauthenticated_off_box && !allow_unauthenticated {
            eprintln!(
                "\nResult: FAILED\nThis node is reachable off this machine and nothing \
                 authenticates it: every route, including /_admin/*, is open to anyone who can \
                 reach the port.\n  - set [security] enabled = true and mint a key with \
                 `cameodb keygen --role admin`, or\n  - declare profile = \"local\" under [node] \
                 and bind a loopback address, if nothing off-box should reach it.\nThe node \
                 itself will still start in this state; this check will not pass it. Pass \
                 --allow-unauthenticated to accept it and exit 0."
            );
            std::process::exit(1);
        }
        println!(
            "\nResult: OK{}",
            if warnings > 0 {
                format!(
                    " ({} warning(s) — accepted risk for this profile)",
                    warnings
                )
            } else {
                String::new()
            }
        );
        return Ok(());
    }

    if args
        .iter()
        .skip(1)
        .any(|arg| arg == "--help" || arg == "-h")
    {
        println!(
            "cameodb {}\n\n\
             Usage:\n  \
             cameodb [OPTIONS]\n  \
             cameodb generate-config [--profile <local|internal|external>]\n  \
             cameodb check-config [-c <PATH>] [--allow-unauthenticated]\n  \
             cameodb keygen --role <admin|maintainer|writer|reader|provisioner>\n  \
             cameodb compact [-c <PATH>] [--index <NAME>]... [--dry-run] [--jobs <N>] [--rewrite [--keep]]\n  \
             cameodb migrate [-c <PATH>]\n  \
             cameodb unlock <DATA PATH>...\n  \
             cameodb service run [OPTIONS]                (Windows)\n  \
             cameodb client <subcommand>\n\n\
             Options:\n\
             {}\n  \
             -h, --help                                  Show this help message\n  \
             -V, --version                               Show version information\n\n\
             Commands:\n  \
             generate-config  Print a sample configuration file\n  \
             check-config     Report the security posture of a config and exit non-zero if it fails.\n  \
             \u{20}                 Also fails a network-reachable node with no authentication, which\n  \
             \u{20}                 the node itself only warns about; --allow-unauthenticated accepts it\n  \
             keygen           Mint an API key and print the [[security.api_keys]] stanza for it\n  \
             compact          With the node stopped, shrink its redb files to the data they hold.\n  \
             \u{20}                 A delete frees space inside a file but never returns it to disk;\n  \
             \u{20}                 --dry-run reports what each file would give back and changes nothing;\n  \
             \u{20}                 every file at once unless --jobs N limits it; --rewrite copies each\n  \
             \u{20}                 file into a new one instead, --keep keeping the original; --index\n  \
             \u{20}                 NAME limits it to one index's files\n  \
             migrate          With the node stopped, upgrade its data to this build's layout, as\n  \
             \u{20}                 its first start would\n  \
             unlock           Remove the record that claims a data directory for a process that is\n  \
             \u{20}                 gone: one on another host, such as a removed container\n  \
             service          Windows: what the installed CameoDB service runs; not for a console\n  \
             client           Run the bundled client CLI: {}.\n  \
             \u{20}                 Each also runs without the word client: cameodb health\n\n\
             `cameodb <command> --help` describes each command.\n\n\
             Client examples:\n  \
             cameodb client health\n  \
             cameodb client list indexes\n  \
             cameodb client --connect http://host:9480 search myindex \"foo bar\" --limit 5\n\n\
             Configuration sources, highest precedence first: command-line options, then the\n  \
             CAMEODB_* environment variables shown above, then the config file, then defaults.",
            env!("CARGO_PKG_VERSION"),
            config::cli_help(),
            client::command_names().join(", "),
        );
        return Ok(());
    }

    // Initialize tracing before loading config, so that which config file was chosen — and
    // any complaint about it — is visible rather than swallowed.
    let logging = logging::init();

    // Load configuration: command line over environment over file over defaults.
    let cli_overrides = config::CliOverrides::parse(args.into_iter().skip(1))?;
    let cameodb_config = CameoDbConfig::load_unvalidated(&cli_overrides)?;
    // Its level and log file before it is validated, so that a config the node refuses is
    // refused into the log file too — the only place a Windows service's errors can be read.
    logging.apply(&cameodb_config.logging)?;
    if let Err(e) = cameodb_config.validate() {
        tracing::error!("Refusing to start: {e:#}");
        return Err(e);
    }

    #[cfg(unix)]
    open_files::report();

    // Every data directory claimed before anything in it is read — node_identity.json, a store,
    // metadata.redb. redb's own locks do not cross a container's bind mount, and the port is
    // bound only after every store is open, so neither stops a second process in time. Held
    // until `run` returns; dropping it removes the owner records.
    let mut data_lock =
        match data_lock::DataDirLock::acquire(&cameodb_config.storage.data_paths, "node") {
            Ok(lock) => lock,
            Err(e) => {
                tracing::error!("Refusing to start: {e:#}");
                return Err(e);
            }
        };

    // The live key ring, behind the handle `/_admin/keys/reload` and SIGHUP swap. The
    // overrides move into it — they are re-applied on every reload, which is how an
    // `--api-key-hash` key survives the file being re-read.
    let keyring = Arc::new(auth::KeyReloader::new(
        cli_overrides,
        cameodb_config.security.clone(),
    )?);

    // The node's OAuth server for MCP clients, when `[security.oauth]` is on. Read here rather
    // than at the first request, so a missing or malformed secret stops the node at startup
    // instead of failing every sign-in.
    let oauth = oauth::OAuth::load(&cameodb_config.security.oauth)?;
    if let Some(oauth) = &oauth {
        tracing::info!(issuer = %oauth.issuer(), resource = %oauth.resource(), "OAuth for MCP clients enabled");
    }

    // Name every configured key once at startup. The point is the `key_id`: an audit line or
    // a rejection carrying one has to be traceable back to a team without the key itself ever
    // appearing in a log. `validate()` already resolved these, so this cannot fail.
    for entry in keyring.current().entries() {
        tracing::info!(
            key_id = %entry.key_id(),
            label = %entry.label(),
            role = %entry.role(),
            indexes = %entry.scope_summary(),
            auth_enabled = keyring.current().enabled(),
            "🔑 API key loaded"
        );
    }

    // Load the TLS material here, before storage is opened and before the startup banner
    // is printed. Loading it at bind time meant a bad certificate — or a missing crypto
    // provider — surfaced as a panic *after* the banner claimed the server was up.
    let tls_config = match &cameodb_config.network.http.tls {
        tls if tls.enabled => {
            let cert_file = tls
                .cert_file
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("TLS enabled but cert_file not configured"))?;
            let key_file = tls
                .key_file
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("TLS enabled but key_file not configured"))?;
            tracing::info!(
                cert_file = %cert_file.display(),
                key_file = %key_file.display(),
                "Loading TLS certificate and key"
            );
            let loaded = axum_server::tls_rustls::RustlsConfig::from_pem_file(cert_file, key_file)
                .await
                .map_err(|e| {
                    anyhow::anyhow!(
                        "Failed to load TLS certificate '{}' and key '{}': {}",
                        cert_file.display(),
                        key_file.display(),
                        e
                    )
                })?;
            Some(loaded)
        }
        _ => None,
    };

    // Establish deterministic node identity from libp2p keypair
    let primary_path = cameodb_config
        .storage
        .primary_path()
        .cloned()
        .expect("storage.data_paths must contain at least one entry");

    let (keypair, identity) = swarm::load_node_identity(&primary_path)?;
    data_lock.record_node(format!("{} ({})", identity.name, identity.uuid))?;

    let node_clustered = cameodb_config.network.cluster.enabled;

    // Create node configuration from loaded config
    let node_config = NodeConfig {
        storage_path: primary_path.clone(),
        storage_paths: cameodb_config.storage.data_paths.clone(),
        max_shards: cameodb_config.storage.max_shards_per_node,
        // The same timeout the HTTP layer enforces, so a read that has already outlived its
        // request is refused at dequeue rather than run for a client that has gone.
        request_timeout_secs: cameodb_config.effective_request_timeout_secs(),
        indexer_memory_min_mb: cameodb_config.search.indexer_memory_min_mb,
        indexer_memory_max_mb: cameodb_config.search.indexer_memory_max_mb,
        total_memory_limit_mb: cameodb_config.limits.total_memory_limit_mb,
        max_open_indexes: cameodb_config.effective_max_open_indexes(),
        memory_pressure_threshold_percent: cameodb_config.search.memory_pressure_threshold_percent,
        search_threads: cameodb_config.search.search_threads,
        wal_sync: cameodb_config.storage.wal_sync,
        quick_repair: cameodb_config.storage.quick_repair,
        document_compression: cameodb_config.storage.document_compression,
        default_batch_size: cameodb_config.storage.default_batch_size,
        indexer_num_threads: cameodb_config.search.indexer_num_threads,
        merge_num_threads: cameodb_config.search.merge_num_threads,
        reclaim_deleted_ratio: cameodb_config.search.reclaim_deleted_ratio,
        writer_shutdown_timeout_secs: 30,
        supervisor_timeout_secs: cameodb_config.search.supervisor_timeout_secs,
        commit_interval_ms: cameodb_config.search.commit_interval_ms,
        writer_core_affinity: cameodb_config.storage.writer_core_affinity,
        shard_affine_dispatch: cameodb_config.storage.shard_affine_dispatch,
        worker_core_affinity: cameodb_config.storage.worker_core_affinity,
        clustered: node_clustered,
        implicit_index_creation: cameodb_config.security.implicit_index_creation,
        tenant_quotas: keyring.tenant_limits(),
        query_policy: storage::QueryPolicy {
            grep_max_candidates: cameodb_config.search.grep_max_candidates,
            max_query_clauses: cameodb_config.search.max_query_clauses,
            ..cameodb_config.security.limits.query_policy()
        },
    };

    // Create the NodeOrchestrator actor
    let mut orchestrator = NodeOrchestrator::new(
        node_config,
        identity,
        cameodb_config.search.default_search_limit,
        cameodb_config.search.max_concurrent_shard_searches,
    )
    .await?;

    // Capture node_id early for remote registration
    let node_id = orchestrator.identity().uuid;
    let node_name = orchestrator.identity().name.clone();

    // The cluster bookkeeping in `metadata.redb`, checked before it is read. A damaged file is
    // set aside and rebuilt on a single node, and refused with its remedy on a cluster member, as
    // is one that is gone from beside shards that hold an index.
    let held_index = orchestrator
        .shard_stores()
        .iter()
        .find_map(cluster_coordinator::live_index_of)
        .map(|held| held.index);
    let opened =
        ClusterStateStore::open_for_startup(&primary_path, node_clustered, held_index.as_deref());
    let (state_store, persisted_cluster) = match opened {
        Ok(opened) => opened,
        Err(e) => {
            tracing::error!("Refusing to start: {e:#}");
            return Err(e);
        }
    };
    let state_store = Arc::new(state_store);

    // What was changed through the API about the node itself: the MCP texts and the
    // answer shapes.
    let system_store = Arc::new(system_store::SystemStore::open(&primary_path, node_id)?);
    orchestrator.set_system_store(Arc::clone(&system_store));

    // Initialize distributed cluster with derived remote messaging limits
    let distributed_cluster = DistributedCluster::new(
        cameodb_config.network.cluster.clone(),
        node_id,
        orchestrator.identity().name.clone(),
        keypair,
        cameodb_config.effective_remote_message_size_bytes(),
        cameodb_config.effective_remote_timeout_secs(),
    );

    // Create shared remote peer pool for cached actor ref lookups
    let remote_peer_pool = Arc::new(RemotePeerPool::with_peer_timeout(Duration::from_secs(
        cameodb_config.effective_remote_timeout_secs(),
    )));

    // Create ClusterCoordinator but DON'T start swarm yet
    let coordinator = if let Some(persisted) = persisted_cluster {
        tracing::info!(
            "Restoring cluster from persisted state: {} nodes, {} shards expected",
            persisted.nodes.len(),
            persisted.shards.len()
        );
        let mut c = ClusterCoordinator::new_with_persisted_state(
            distributed_cluster,
            persisted,
            state_store.clone(),
        );
        c.set_remote_peer_pool(Arc::clone(&remote_peer_pool));
        c
    } else {
        tracing::info!("Fresh cluster boot, no persisted state");
        let mut coordinator = ClusterCoordinator::new(distributed_cluster);
        coordinator.set_state_store(state_store.clone());
        coordinator.set_remote_peer_pool(Arc::clone(&remote_peer_pool));
        coordinator
    };

    // NOW spawn the coordinator actor
    let coordinator_actor = ClusterCoordinator::spawn(coordinator);

    // Set coordinator reference on orchestrator FIRST
    orchestrator.set_coordinator(coordinator_actor.clone());
    orchestrator.set_remote_peer_pool(Arc::clone(&remote_peer_pool));

    // NOW initialize default shards (after coordinator is set)
    // Shards are the node's: created here only on empty data paths, and found on disk on every
    // later start, when num_shards_init is not read. The report below says which happened. No
    // shard open is empty paths: a node that found some and could open none did not start.
    let init_shards = cameodb_config.storage.num_shards_init;
    let mut shards_created = false;
    if orchestrator.shard_count() == 0 && init_shards > 0 {
        let started = orchestrator.create_initial_shards(init_shards).await;
        println!("Initialized {started} shards");
        shards_created = true;
    }
    let active_shards = orchestrator.shard_count();
    let shards_line = cameodb_config
        .storage
        .shard_report(active_shards, shards_created);

    // Register all shards with coordinator (including newly created ones)
    if let Err(err) = orchestrator.register_all_shards_with_coordinator().await {
        tracing::warn!(error = %err, "Failed to register shards with coordinator");
    }

    println!("NodeOrchestrator started successfully");
    println!(
        "Node identity: {} ({})",
        orchestrator.identity().name,
        orchestrator.identity().uuid
    );
    let node_label = cameodb_config.node.label.as_deref().map(str::trim);
    let node_label = node_label
        .filter(|label| !label.is_empty())
        .map(str::to_string);
    if let Some(label) = &node_label {
        println!("Node label: {label}");
    }
    println!("Active shards: {}", orchestrator.shard_count());

    // Spawn the worker pool BEFORE spawning the actor (we need &mut access)
    orchestrator.spawn_worker_pool();
    let worker_tx = orchestrator.worker_tx();
    let shared_routing_ring = orchestrator.shared_routing_ring();
    let shard_placement = orchestrator.shard_placement();
    // Taken before the orchestrator is moved into its actor, so the health endpoint can probe
    // writer liveness with an atomic load rather than a message the work path could delay.
    let writer_liveness = orchestrator.writer_liveness();
    let read_pool_health = orchestrator.read_pool_health();
    // Same reason, and the admission guard needs it on every request: the backlog estimate the
    // front door refuses against, so an overloaded node says no before reading a body.
    let queue_load = orchestrator.queue_load();

    // NOW spawn the NodeOrchestrator as an actor (after all setup is done)
    // Taken before the actor is consumed by `spawn`: the router gates the mailbox lane against
    // the estimate the orchestrator writes, so both ends must hold the same handle.
    let mailbox_lane = orchestrator.mailbox_lane();
    // Read before the orchestrator moves into its actor: the coordinator decides a join from them.
    let shard_stores = orchestrator.shard_stores();
    let health_stores = shard_stores.iter().map(Arc::downgrade).collect();
    let orchestrator_ref = NodeOrchestrator::spawn(orchestrator);
    let remote_name = orchestrator_remote_name(&node_id);

    // Set orchestrator reference on coordinator for coordinated operations
    let _ = coordinator_actor
        .ask(crate::cluster_coordinator::SetLocalOrchestrator {
            orchestrator: orchestrator_ref.clone(),
            stores: shard_stores,
            system_store: Arc::clone(&system_store),
        })
        .await;

    // The ring the last run left, before anything can be asked of this node, by a peer or over HTTP:
    // on a ring of its own shards alone, a restarted member kept writes that belong to the others.
    let (topology_tx, mut topology_rx) =
        tokio::sync::watch::channel(crate::cluster_coordinator::Topology::default());
    coordinator_actor
        .ask(SubscribeTopology {
            subscriber: topology_tx,
        })
        .await
        .context("the cluster coordinator stopped as the node started")?;
    let topology = topology_rx.borrow_and_update().clone();
    orchestrator_ref
        .ask(UpdateTopology { topology })
        .await
        .context("the orchestrator stopped as the node started")?;

    // Spawn task to forward topology updates from coordinator to orchestrator. Rings that
    // change while a `tell` waits on a busy mailbox collapse into the newest one.
    let orchestrator_for_updates = orchestrator_ref.clone();
    tokio::spawn(async move {
        while topology_rx.changed().await.is_ok() {
            let topology = topology_rx.borrow_and_update().clone();
            if let Err(e) = orchestrator_for_updates
                .tell(UpdateTopology { topology })
                .await
            {
                tracing::warn!(error = %e, "Failed to forward topology update to orchestrator");
            }
        }
    });

    // The swarm, once this node's shards are registered. A node that is to be a member of a cluster
    // and cannot be reached as one does not start: alone it would report a healthy cluster of one,
    // and take writes that the others never see.
    let started = coordinator_actor.ask(InitSwarm).await;
    if cameodb_config.network.cluster.enabled {
        let peer_id = started.map_err(|err| match err {
            kameo::error::SendError::HandlerError(err) => err,
            stopped => anyhow::anyhow!("the cluster coordinator: {stopped}"),
        });
        let peer_id = peer_id.context("Cannot take part in the cluster")?;
        println!("🌐 Distributed swarm initialized:");
        println!(
            "  📡 Cluster: {}",
            cameodb_config.network.cluster.cluster_name
        );
        println!("  🆔 Peer ID: {peer_id}");
        if let Ok(status) = coordinator_actor.ask(GetStatus).await {
            println!("  🔗 Total nodes: {}", status.total_nodes);
            println!("  ✅ Connected: {}", status.connected_nodes);
        }
        // Where peers find both. Together, since each waits for the peers this node has met.
        tokio::join!(
            register_for_peers(&coordinator_actor, format!("coordinator-{node_id}")),
            register_for_peers(&orchestrator_ref, remote_name)
        );
    } else {
        println!("🏠 Running in single-node mode (cluster disabled)");
    }

    // Create RouterActor with ActorRefs and messaging config
    let router_actor = RouterActor::with_config(
        node_id,
        orchestrator_ref.clone(),
        coordinator_actor.clone(),
        &cameodb_config.network.cluster.messaging,
        cameodb_config.effective_remote_timeout_secs(),
        StreamingSearchConfig::from_search_config(&cameodb_config.search),
        cameodb_config.search.default_search_limit,
        worker_tx,
        Arc::clone(&remote_peer_pool),
        ShardAffineConfig {
            routing_ring: shared_routing_ring,
            enabled: cameodb_config.storage.shard_affine_dispatch,
        },
        shard_placement,
        cameodb_config.network.cluster.enabled,
        mailbox_lane,
    );

    // Started before the router, so the writer thread is already draining when the first
    // request arrives rather than being spun up on the request path.
    let audit_sink = audit::AuditSink::start(&cameodb_config.security.audit);

    let app_state = AppState {
        index_counts: Default::default(),
        node_id,
        node_name,
        node_label,
        pages: cameodb_config.pages(),
        router: router_actor,
        coordinator: coordinator_actor.clone(),
        stream_batch_size: cameodb_config.search.stream_batch_size,
        max_record_size_bytes: cameodb_config.limits.max_record_size_mb * 1024 * 1024,
        max_body_size_bytes: cameodb_config.effective_max_body_size_mb() * 1024 * 1024,
        rate_limiter: std::sync::Arc::new(
            ratelimit::RateLimiter::new(cameodb_config.security.limits.clone()).with_key_rates({
                // A key's own rates and its tenant's live in the key ring, so a reload changes
                // them on the next request, and the buckets the limiter keeps stay (R12).
                let keys = Arc::clone(&keyring);
                Arc::new(move |key_id: &str| keys.current().rates_of(key_id))
            }),
        ),
        max_search_limit: cameodb_config.security.limits.max_search_limit,
        max_federated_indexes: cameodb_config.security.limits.max_federated_indexes,
        default_array_limit: cameodb_config.search.default_array_limit,
        match_elements_first: cameodb_config.search.match_elements_first,
        delete_max_docs: cameodb_config.search.delete_max_docs,
        description_limits: cameodb_config.mcp.description_limits(),
        max_array_limit: cameodb_config.security.limits.max_array_limit,
        max_response_bytes: cameodb_config.effective_max_response_bytes(),
        audit: Arc::clone(&audit_sink),
        keyring: Arc::clone(&keyring),
        oauth,
        tenants: Arc::new(tenants::TenantStore::new(
            Arc::clone(&keyring),
            node_id.to_string(),
        )),
        system_store: Arc::clone(&system_store),
        writer_liveness,
        shard_stores: health_stores,
        read_pool_health,
        queue_load,
        request_timeout: Duration::from_secs(cameodb_config.effective_request_timeout_secs()),
    };

    // Create the HTTP router with shared state and body limit derived from max_record_size_mb
    let (app, mcp_handle) = create_router(
        app_state,
        &http_server::RouterConfig {
            max_body_size_mb: cameodb_config.effective_max_body_size_mb(),
            cors_allowed_origins: &cameodb_config.network.http.cors_allowed_origins,
            allowed_hosts: &cameodb_config.network.http.allowed_hosts,
            bind_address: &cameodb_config.network.http.bind_address,
            max_concurrent_requests: cameodb_config.network.http.max_concurrent_requests,
            request_timeout_secs: cameodb_config.effective_request_timeout_secs(),
            admin_enabled: cameodb_config.network.http.admin_enabled,
            mcp: &cameodb_config.mcp,
        },
    );

    // SIGHUP — `systemctl reload`, an operator's `kill -HUP` — runs the same reload the
    // `POST /_admin/keys/reload` endpoint drives, and re-reads the TLS certificate and key when
    // the node serves HTTPS, so a renewed certificate (certbot's deploy hook, an internal CA's
    // rotation) takes effect without a restart. A refused reload is a log line, never fatal:
    // the ring and the certificate that were already in use stay in use.
    #[cfg(unix)]
    {
        let keys = Arc::clone(&keyring);
        // The handle is shared with the listener, so a reload swaps what the next handshake
        // presents; connections already open keep the certificate they began with.
        let tls_reload = tls_config.clone().zip(
            cameodb_config
                .network
                .http
                .tls
                .cert_file
                .clone()
                .zip(cameodb_config.network.http.tls.key_file.clone()),
        );
        tokio::spawn(async move {
            use tokio::signal::unix;
            let mut sighup = match unix::signal(unix::SignalKind::hangup()) {
                Ok(sighup) => sighup,
                Err(err) => {
                    tracing::warn!(error = %err, "could not subscribe to SIGHUP; key reload is HTTP-only");
                    return;
                }
            };
            while sighup.recv().await.is_some() {
                match keys.reload() {
                    Ok(report) => {
                        tracing::info!(keys = %report.summary, "SIGHUP: key ring reloaded")
                    }
                    Err(err) => tracing::warn!("SIGHUP key reload refused: {err:#}"),
                }
                if let Some((tls, (cert_file, key_file))) = &tls_reload {
                    match tls.reload_from_pem_file(cert_file, key_file).await {
                        Ok(()) => tracing::info!(
                            cert_file = %cert_file.display(),
                            "SIGHUP: TLS certificate reloaded"
                        ),
                        Err(err) => tracing::warn!(
                            cert_file = %cert_file.display(),
                            "SIGHUP TLS reload refused, keeping the certificate in use: {err:#}"
                        ),
                    }
                }
            }
        });
    }

    // An included key or tenant file changed on disk reloads the ring without a signal — on
    // every platform, which on Windows is the only reload there is besides the endpoint.
    key_watch::spawn(Arc::clone(&keyring));

    // Extract HTTP configuration
    let http_config = &cameodb_config.network.http;
    let bind_address = format!("{}:{}", http_config.bind_address, http_config.port);

    // Taken here, before the banner says the node is up, and for HTTPS as for HTTP: bound inside
    // the server's task, a port in use left an HTTPS node running that served nobody.
    let listener = tokio::net::TcpListener::bind(&bind_address)
        .await
        .with_context(|| format!("Cannot listen on {bind_address}"))?;

    // Print startup information
    let protocol = if http_config.tls.enabled {
        "https"
    } else {
        "http"
    };
    println!(
        "🚀 CameoDB {} Server starting on {}://{}",
        protocol.to_uppercase(),
        protocol,
        bind_address
    );
    let admin_enabled = cameodb_config.network.http.admin_enabled;
    let mcp_enabled = cameodb_config.mcp.enabled;
    let legacy_sse_enabled = mcp_enabled && cameodb_config.mcp.legacy_sse_enabled;

    println!("🎯 API endpoints:");
    println!("  POST /api/{{index}}/search - Standard search");
    println!("  POST /api/{{index}}/search/stream - Streaming search");
    println!("  PUT  /api/{{index}}/document - Write document");
    println!("  DELETE /api/{{index}}/document - Delete document");
    println!("  POST /api/{{index}}/document/stream - Streaming write");
    println!("  POST /api/{{index}}/_bulk - Bulk write documents");
    println!("  POST /api/{{index}}/_bulk/delete - Bulk delete documents");
    println!("  PUT  /api/{{index}}/_config - Create/update index schema");
    println!("  GET  /api/{{index}}/_config - Retrieve index schema");
    println!("  PATCH /api/{{index}}/_schema - Update index schema");
    println!("  DELETE /api/{{index}} - Delete index (?delete_schema=true/false)");
    println!("  GET  /_indexes - List all indexes with statistics");
    println!("  GET  /_cluster/_indexes - List cluster indexes");
    println!("  GET  /_cluster/health - Health check");

    if admin_enabled {
        println!("  GET  /_admin/memory - Memory statistics (jemalloc + process)");
        println!(
            "  POST /_admin/memory/purge - Trigger jemalloc memory purge (?force=true for aggressive)"
        );
        println!("  GET  /_admin/workers - Worker pool statistics");
        println!("  GET  /_admin/audit - Read the audit trail");
        println!("  POST /_admin/keys/reload - Reload API keys from config (also on SIGHUP)");
        println!("  POST /_admin/index/{{index}}/commit - Force index writer commit");
        println!(
            "  POST /_admin/index/{{index}}/merge - Merge segments, dropping deleted documents"
        );
        println!("  POST /_admin/index/{{index}}/evict-writer - Evict index writer from cache");
    } else {
        println!("  (Admin endpoints are disabled)");
    }

    if mcp_enabled {
        println!(
            "  POST /mcp - MCP Streamable HTTP endpoint (JSON-RPC, returns MCP-Session-Id on initialize)"
        );
        println!("  GET  /mcp - MCP Streamable HTTP listening stream (SSE)");
        println!("  DELETE /mcp - MCP Streamable HTTP session termination (MCP-Session-Id header)");
        if legacy_sse_enabled {
            println!("  GET  /mcp/sse - MCP legacy SSE transport endpoint");
            println!("  POST /mcp/sse - MCP legacy compatibility HTTP endpoint");
            println!("  POST /mcp/messages?session_id=... - MCP legacy JSON-RPC message endpoint");
        } else {
            println!("  (MCP legacy SSE transport is not mounted)");
        }
        println!(
            "  MCP protocol: 2025-06-18 (negotiated), capabilities: tools, resources, prompts"
        );
    } else {
        println!("  (MCP is disabled, /mcp is not mounted)");
    }

    let pages = cameodb_config.pages();
    if pages.studio {
        println!("  GET  /studio/ - CameoDB Studio: open {protocol}://{bind_address}/studio/");
        if let Some(changed) = system_store.changed_studio().as_ref() {
            let files: Vec<&str> = changed.names().collect();
            match changed.off(keyring.current().enabled()) {
                None => tracing::info!(?files, "Studio is served with files changed here"),
                Some(why) => tracing::warn!(
                    ?files,
                    "Studio's changed files are kept and not served: {why} (`cameodb studio \
                     accept`)"
                ),
            }
        }
    } else {
        println!("  (Studio is not served)");
    }
    if pages.console {
        println!("  GET  /console/ - CameoDB Console: open {protocol}://{bind_address}/console/");
    } else {
        println!("  (The Console is not served)");
    }

    println!();
    println!("⚙️  Configuration:");
    println!("  Data Paths: {:?}", cameodb_config.storage.data_paths);
    println!("  Number of shards: {shards_line}");
    let durability_label = if cameodb_config.storage.wal_sync {
        "Immediate"
    } else {
        "Eventual"
    };
    println!("  Durability: {}", durability_label);
    println!(
        "  Crash repair: {}",
        if cameodb_config.storage.quick_repair {
            "quick (allocator state recorded per commit)"
        } else {
            "full (a restart after a crash scans each shard's file)"
        }
    );
    println!(
        "  Document compression: {}",
        cameodb_config.storage.document_compression
    );
    println!(
        "  Indexer Memory: {}-{}MB",
        cameodb_config.search.indexer_memory_min_mb, cameodb_config.search.indexer_memory_max_mb
    );
    println!(
        "  Total Memory Limit: {}MB",
        cameodb_config.limits.total_memory_limit_mb
    );
    println!(
        "  Max Record Size: {}MB (HTTP body: {}MB, remote msg: {}MB, timeout: {}s)",
        cameodb_config.limits.max_record_size_mb,
        cameodb_config.effective_max_body_size_mb(),
        cameodb_config.effective_remote_message_size_bytes() / (1024 * 1024),
        cameodb_config.effective_request_timeout_secs()
    );
    println!(
        "  Max Concurrent Requests: {}",
        cameodb_config.network.http.max_concurrent_requests
    );
    println!();
    if let Some(ignored) = cameodb_config.ignored_settings_report() {
        println!("⚠️  {ignored}");
    }
    // `validate()` already accepted this config, so this only re-renders the decision.
    match posture::evaluate(&cameodb_config) {
        Ok(p) => print!("🔒 {}", p.render()),
        Err(e) => println!("🔒 Security profile: unavailable ({})", e),
    }
    println!();
    println!("Press Ctrl+C to shutdown...");
    println!();

    // Start the HTTP server with configured address
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();

    // Under TLS the drain is driven by an `axum_server::Handle` rather than the oneshot,
    // so Phase 2 of shutdown can actually finish instead of waiting out its full timeout
    // and then cutting in-flight requests.
    let tls_handle = tls_config.as_ref().map(|_| axum_server::Handle::new());

    let server_handle = if let Some(tls_config) = tls_config {
        let handle = tls_handle.clone().expect("handle created alongside config");
        let server = axum_server::from_tcp_rustls(listener.into_std()?, tls_config)?;

        tokio::spawn(async move {
            if let Err(e) = server
                .handle(handle)
                .serve(app.into_make_service_with_connect_info::<std::net::SocketAddr>())
                .await
            {
                eprintln!("HTTPS server error: {}", e);
            }
        })
    } else {
        // TLS disabled: use regular axum with TCP listener
        tokio::spawn(async move {
            if let Err(e) = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            {
                eprintln!("HTTP server error: {}", e);
            }
        })
    };

    #[cfg(windows)]
    service::node_started();

    // Wait for shutdown signal (Ctrl+C or systemctl stop). The listeners outlive the first
    // signal: the watchdog takes them, so a second one ends the process instead of being
    // swallowed by a handler nobody polls any more.
    #[cfg(unix)]
    let second_signal = {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigint = signal(SignalKind::interrupt())
            .map_err(|e| anyhow::anyhow!("Failed to setup SIGINT handler: {}", e))?;
        let mut sigterm = signal(SignalKind::terminate())
            .map_err(|e| anyhow::anyhow!("Failed to setup SIGTERM handler: {}", e))?;

        tokio::select! {
            _ = sigint.recv() => tracing::info!("Received SIGINT (Ctrl+C), shutting down..."),
            _ = sigterm.recv() => {
                tracing::info!("Received SIGTERM (systemctl stop), shutting down...")
            }
            _ = crate::cluster_coordinator::JOIN_REFUSED.notified() => {
                tracing::error!("The cluster refused this node's shards, shutting down...")
            }
        }
        async move {
            tokio::select! {
                _ = sigint.recv() => "SIGINT",
                _ = sigterm.recv() => "SIGTERM",
            }
        }
    };

    #[cfg(windows)]
    let second_signal = {
        use tokio::signal::windows;

        let mut sigint = windows::ctrl_c()
            .map_err(|e| anyhow::anyhow!("Failed to setup Ctrl+C handler: {}", e))?;
        let mut sigclose = windows::ctrl_close()
            .map_err(|e| anyhow::anyhow!("Failed to setup CTRL_CLOSE handler: {}", e))?;
        let mut sigshutdown = windows::ctrl_shutdown()
            .map_err(|e| anyhow::anyhow!("Failed to setup CTRL_SHUTDOWN handler: {}", e))?;

        tokio::select! {
            _ = sigint.recv() => tracing::info!("Received CTRL+C, shutting down..."),
            _ = sigclose.recv() => {
                tracing::info!("Received CTRL_CLOSE (console closed), shutting down...")
            }
            _ = sigshutdown.recv() => {
                tracing::info!("Received CTRL_SHUTDOWN (system shutting down), shutting down...")
            }
            // A service gets none of the console events above: Windows asks it to stop through
            // the service manager instead.
            _ = service::STOP.notified() => {
                tracing::info!("Windows asked the service to stop, shutting down...")
            }
            _ = crate::cluster_coordinator::JOIN_REFUSED.notified() => {
                tracing::error!("The cluster refused this node's shards, shutting down...")
            }
        }
        async move {
            tokio::select! {
                _ = sigint.recv() => "CTRL+C",
                _ = sigclose.recv() => "CTRL_CLOSE",
                _ = sigshutdown.recv() => "CTRL_SHUTDOWN",
            }
        }
    };
    println!("Shutting down gracefully (press Ctrl+C again to force)...");

    let shutdown_start = std::time::Instant::now();
    tracing::info!(
        "Starting graceful shutdown (emergency timeout: {}s)",
        EMERGENCY_SHUTDOWN_TIMEOUT_SECS
    );
    spawn_shutdown_watchdog(second_signal);

    // Phase 1: Shutdown MCP sessions (timeout: 5s)
    tracing::info!(
        "Phase 1/5: Closing MCP sessions (timeout: {}s)...",
        MCP_SHUTDOWN_TIMEOUT_SECS
    );
    match timeout(
        Duration::from_secs(MCP_SHUTDOWN_TIMEOUT_SECS),
        mcp_handle.shutdown(),
    )
    .await
    {
        Ok(()) => tracing::info!("MCP sessions closed successfully"),
        Err(_) => tracing::warn!(
            "MCP shutdown timed out after {}s, continuing...",
            MCP_SHUTDOWN_TIMEOUT_SECS
        ),
    }

    // Phase 2: Drain HTTP server (timeout: 10s)
    tracing::info!(
        "Phase 2/5: Draining HTTP connections (timeout: {}s)...",
        HTTP_DRAIN_TIMEOUT_SECS
    );
    let _ = shutdown_tx.send(());
    if let Some(handle) = &tls_handle {
        handle.graceful_shutdown(Some(Duration::from_secs(HTTP_DRAIN_TIMEOUT_SECS)));
    }
    match timeout(Duration::from_secs(HTTP_DRAIN_TIMEOUT_SECS), server_handle).await {
        Ok(Ok(())) => tracing::info!("HTTP server drained successfully"),
        Ok(Err(e)) => tracing::warn!("HTTP server ended with error: {}", e),
        Err(_) => tracing::warn!(
            "HTTP drain timed out after {}s, forcing close...",
            HTTP_DRAIN_TIMEOUT_SECS
        ),
    }

    // Phase 3: Shutdown all shards (timeout: 60s)
    tracing::info!(
        "Phase 3/5: Shutting down all shards (timeout: {}s)...",
        SHARD_SHUTDOWN_TIMEOUT_SECS
    );
    match timeout(
        Duration::from_secs(SHARD_SHUTDOWN_TIMEOUT_SECS),
        orchestrator_ref.ask(crate::node::ShutdownAllShards),
    )
    .await
    {
        Ok(Ok(())) => tracing::info!("All shards shut down successfully"),
        Ok(Err(e)) => tracing::error!(error = %e, "Shard shutdown failed"),
        Err(_) => tracing::error!(
            "Shard shutdown timed out after {}s - data may not be persisted!",
            SHARD_SHUTDOWN_TIMEOUT_SECS
        ),
    }

    // Phase 4: Shut down the dedicated read thread pool (timeout: 10s).
    //
    // After the shards, because their shutdown is what the last reads run against, and before
    // the completion message, because `Drop` can only detach these threads — leaving the line
    // that says the process is exiting cleanly to be printed while eight of them are still
    // being torn down.
    tracing::info!(
        "Phase 4/5: Shutting down read thread pool (timeout: {}s)...",
        READ_RUNTIME_SHUTDOWN_TIMEOUT_SECS
    );
    // The handler's own bound is `READ_RUNTIME_SHUTDOWN_TIMEOUT_SECS`; this one is the
    // backstop for a reply that never arrives, so it has to be the looser of the two or a
    // shutdown that used its full budget would be reported as a hang.
    let read_pool_reply_timeout = Duration::from_secs(READ_RUNTIME_SHUTDOWN_TIMEOUT_SECS + 5);
    match timeout(
        read_pool_reply_timeout,
        orchestrator_ref.ask(crate::node::ShutdownReadRuntime {
            timeout: Duration::from_secs(READ_RUNTIME_SHUTDOWN_TIMEOUT_SECS),
        }),
    )
    .await
    {
        Ok(Ok(())) => tracing::info!("Read thread pool shut down successfully"),
        Ok(Err(e)) => {
            tracing::error!(error = %e, "Could not reach the orchestrator to shut down the read thread pool")
        }
        Err(_) => tracing::error!(
            "Read thread pool shutdown did not report back within {}s",
            READ_RUNTIME_SHUTDOWN_TIMEOUT_SECS + 5
        ),
    }

    // Phase 5: Shutdown coordinator (timeout: 10s)
    tracing::info!(
        "Phase 5/5: Shutting down coordinator (timeout: {}s)...",
        COORDINATOR_SHUTDOWN_TIMEOUT_SECS
    );
    match timeout(
        Duration::from_secs(COORDINATOR_SHUTDOWN_TIMEOUT_SECS),
        coordinator_actor.ask(ShutdownSwarm),
    )
    .await
    {
        Ok(Ok(())) => tracing::info!("Coordinator shut down successfully"),
        Ok(Err(e)) => tracing::warn!("Coordinator shutdown error: {}", e),
        Err(_) => tracing::warn!(
            "Coordinator shutdown timed out after {}s",
            COORDINATOR_SHUTDOWN_TIMEOUT_SECS
        ),
    }

    // Last, after every other subsystem has had its say, so their final refusals and
    // rollups are in the trail rather than lost with the process. On a busy ingest node the
    // open rollup window is every write of the last ten seconds.
    audit_sink.shutdown();

    tracing::info!(
        elapsed_ms = shutdown_start.elapsed().as_millis(),
        "Shutdown complete - process exiting cleanly"
    );
    // A node the cluster refused ends with the reason, and a failing status, so a supervisor
    // shows why it stopped rather than restarting it as if it had been asked to.
    if let Some(reason) = crate::cluster_coordinator::JOIN_REFUSAL.get() {
        anyhow::bail!("this node was refused by the cluster: {reason}");
    }
    Ok(())
}

#[cfg(test)]
mod stop_timeout_tests {
    use super::EMERGENCY_SHUTDOWN_TIMEOUT_SECS;

    /// Whoever stops the node waits longer than the node takes at most: killed before, it leaves
    /// its files open, and without `quick_repair` the next start reads them whole (AA65).
    #[test]
    fn systemd_brew_and_docker_wait_longer_than_the_node_takes_to_stop() {
        let waits = |file: &str, setting: &str| -> Vec<u64> {
            file.lines()
                .filter_map(|line| line.trim().strip_prefix(setting))
                .map(|secs| secs.trim().trim_end_matches('s').parse().unwrap())
                .collect()
        };
        let unit = waits(include_str!("../cameodb.service"), "TimeoutStopSec=");
        let single = include_str!("../../../docker/docker-compose.yml");
        let cluster = include_str!("../../../docker/docker-compose-cluster.yml");
        let brew = waits(include_str!("../macos/cameodb.rb"), "stop_timeout ");
        let single = waits(single, "stop_grace_period:");
        let cluster = waits(cluster, "stop_grace_period:");
        assert_eq!((unit.len(), brew.len()), (1, 1));
        assert_eq!((single.len(), cluster.len()), (1, 3));
        for wait in unit.into_iter().chain(brew).chain(single).chain(cluster) {
            assert!(wait > EMERGENCY_SHUTDOWN_TIMEOUT_SECS, "{wait}");
        }
    }
}

#[cfg(test)]
mod command_line_tests {
    use super::is_client_command;

    /// `cameodb keys` said "Unknown option: keys" while its own help was headed `cameodb keys`: the
    /// list of the client's commands was kept here by hand. And the client may not take a word the
    /// node answers itself, nor an option.
    #[test]
    fn the_client_s_commands_run_without_the_word_client() {
        for word in [
            "client", "health", "search", "mcp", "studio", "keys", "tenants", "groups",
        ] {
            assert!(is_client_command(word), "{word}");
        }
        for word in [
            "generate-config",
            "check-config",
            "keygen",
            "compact",
            "migrate",
            "unlock",
            "service",
            "--config",
            "",
        ] {
            assert!(!is_client_command(word), "{word}");
        }
    }
}
