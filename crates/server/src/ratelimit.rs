//! Rate limiting: what one caller may spend on this node per unit time.
//!
//! The threat this exists for is not a hostile stranger — B1's authentication already
//! answers that — but a `reader` key held by an AI agent that decides to call
//! `search_across_indexes` in a loop. The key is legitimate, every individual call is authorized,
//! and nothing in the capability model has anything to say about *how often*. A search fans
//! out across every shard, so a loop costs the node far more than it costs the agent.
//!
//! A token bucket rather than a fixed window: an agent's traffic is bursty by nature (a
//! plan, then a flurry of lookups, then thinking), and a fixed window either refuses the
//! flurry or is set so loose it never bites. A bucket lets a burst through and then meters
//! the sustained rate, which is the shape the traffic actually has.
//!
//! **Two meters, not one.** Reads and writes are metered separately because they are bounded
//! in different units. A tool call or a search is one request costing one unit; a write is
//! *documents*, and `_bulk` carries five thousand of them in one request that would otherwise
//! cost the same single token as a search returning ten hits. A budget that cannot tell those
//! apart bounds nothing on the expensive side, which is the direction that also grows the disk.
//! So `tool_calls_per_minute` meters calls and `write_documents_per_minute` meters documents,
//! and an operator sets each against what it actually costs this node.
//!
//! **Whose bucket.** Keyed by `key_id` where there is one, and the map is then bounded by the
//! number of keys an operator issued — a caller cannot mint buckets, which is what would
//! otherwise make a limiter its own memory-exhaustion lever. Where there is no key the caller's
//! address is the next best distinction, and it is worth having: on a node with `[security]`
//! off, one shared bucket means the first client to spend it denies every other. That map is
//! bounded too; see [`MAX_ANONYMOUS_BUCKETS`].

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::Instant;

use serde::{Deserialize, Serialize};

/// What a caller may spend.
///
/// Off by default, both meters. An existing deployment that upgrades into this code must not
/// start refusing calls it used to serve — the same reasoning that keeps `[security] enabled`
/// off by default. In particular the write meter does *not* fall back to `tool_calls_per_minute`:
/// an operator who metered tool calls chose a number for tool calls, and quietly charging their
/// bulk ingest against it would be an upgrade that broke ingest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct McpLimitsConfig {
    /// Sustained tool calls per minute per caller. `0` disables limiting entirely.
    ///
    /// Also meters `POST /api/{index}/search` and its streaming form, which ask the node for
    /// exactly the work the `search_index` tool does.
    #[serde(default)]
    pub tool_calls_per_minute: u32,

    /// How much of that allowance may be spent at once. `0` means "one minute's worth",
    /// which is the only default that cannot surprise: the bucket starts full and a caller
    /// under the sustained rate never notices the limiter exists.
    #[serde(default)]
    pub tool_call_burst: u32,

    /// Sustained *documents* per minute per caller on the write surface. `0` disables it.
    ///
    /// Documents rather than requests, because one request is not one unit of work here: a
    /// `_bulk` body may carry thousands, and a stream is unbounded until its body limit. Every
    /// write route is charged what it actually asks the node to index or remove — one for a
    /// single write or delete, the batch size for `_bulk` and `_bulk/delete`, and one charge
    /// per micro-batch for the NDJSON stream, which is the only route whose total is not known
    /// until it has been read.
    #[serde(default)]
    pub write_documents_per_minute: u32,

    /// How much of the write allowance may be spent at once. `0` means one minute's worth.
    ///
    /// Worth setting above the sustained rate here more often than on the read side: an import
    /// is one burst of many documents followed by nothing, and a burst equal to a minute's
    /// sustained rate refuses the second half of a file that a burst of twice that accepts
    /// whole.
    #[serde(default)]
    pub write_burst: u32,

    /// The largest `limit` an MCP search may ask for.
    ///
    /// Unlike the rates above, this one is always in force: a rate of `0` means an agent may
    /// call as often as it likes, but there is no reading of "no ceiling at all" that is a
    /// number, and an absent ceiling is a caller deciding how many hits the node builds for
    /// one request. Raise it if the deployment can afford to; `0` is refused at load rather
    /// than read as unlimited, because a bound whose zero inverts its meaning is a trap.
    #[serde(default = "default_max_search_limit")]
    pub max_search_limit: usize,

    /// The most indexes one `search_across_indexes` call may name.
    ///
    /// The other half of what one call may cost, and always in force for the same reason
    /// `max_search_limit` is. Each name is a scatter-gather across that index's shards, so this
    /// is a multiplier on everything the call does — which is why the rate limiter above
    /// charges a federated search per index named rather than per call. `0` is refused at load
    /// rather than read as unlimited.
    #[serde(default = "default_max_federated_indexes")]
    pub max_federated_indexes: usize,

    /// The largest `array` a search may ask for: the most elements kept of each array in a hit.
    ///
    /// `max_search_limit` bounds how many hits a search returns; this bounds how large one hit
    /// can be, which no count of hits can — a single field of a few hundred thousand addresses
    /// is megabytes on its own. Enforced on every surface, HTTP and MCP alike, and refused
    /// rather than clamped past it. Always in force, and `0` is refused at load for the same
    /// reason as `max_search_limit`.
    #[serde(default = "default_max_array_limit")]
    pub max_array_limit: usize,

    /// Shortest prefix, in characters, that `field:pre*` is expanded for. `0` expands any.
    ///
    /// A prefix becomes a range over the term dictionary, and a range walks every term it covers
    /// with no ceiling. Measured on 10M documents per shard (ROADMAP M8): on a field of hashes
    /// one character covered 625k terms and cost 165 ms of a read thread per shard, two cost
    /// 11 ms, three under 1 ms — each character divides the cost by the size of the field's
    /// alphabet, and nothing else bounds it. A shorter prefix is not refused; it matches the term
    /// as written and the response says so. Unlike the two ceilings above, `0` is honoured as
    /// unlimited: nothing about "expand every prefix" is incoherent, it is only expensive.
    #[serde(default = "default_min_prefix_length")]
    pub min_prefix_length: usize,

    /// Whether a prefix naming no field — a bare `pre*` — searches the default fields.
    ///
    /// On by default. Tantivy's grammar has no unqualified prefix: it drops the `*` and matches
    /// `pre` as a term. On, the node rewrites it into one prefix range per text field that an
    /// unqualified term would search, OR'd together, with `min_prefix_length` applied to each.
    /// The cost is one prefix per default field, which `max_default_fields` bounds — that bound is
    /// what let this default on. Off, a bare prefix matches the literal term and is reported.
    #[serde(default = "default_expand_unqualified_prefix")]
    pub expand_unqualified_prefix: bool,

    /// Most fields an unqualified term searches. `0` searches every one.
    ///
    /// An unqualified term is one clause per default field — every indexed text, string and
    /// JSON field — and its cost grows worse than linearly with their number. Measured on one
    /// shard (ROADMAP M8), where the fields share a vocabulary: at 1M documents a 5-term query
    /// cost 120 ms across 32 fields and 513 ms across 64; at 200k documents it cost 5.2 s across
    /// 400. A query that names its field is unaffected at any width. Past the cap the index's
    /// declared `default_fields`, in order, or else its fields by name, are searched up to the
    /// cap — narrowed, not refused.
    #[serde(default = "default_max_default_fields")]
    pub max_default_fields: usize,

    /// Moved to `[limits] max_response_bytes`. Read from here until 0.4.0.
    ///
    /// Kept as a field rather than left to fall through as an unknown key, because this
    /// section refuses unknown keys: an operator upgrading with the old spelling would not
    /// get a warning, they would get a node that will not start.
    #[serde(default)]
    pub max_response_bytes: Option<usize>,
}

/// The ceiling when an operator sets none.
///
/// Ten thousand hits is the point past which one request stops being one request for this
/// architecture: a search fans out across every shard of an index, and each hit is a redb
/// lookup, a merge entry and a serialized document.
fn default_max_search_limit() -> usize {
    cameodb_mcp::DEFAULT_MAX_SEARCH_LIMIT
}

/// The prefix floor when an operator sets none.
///
/// Two, because one character is where the cost stops being a function of the query and starts
/// being a function of the field: 165 ms per shard against 11 ms for two on the measured hash
/// field, and it grows with the shard. Two still serves the short prefixes people type — `en*`,
/// an id's first pair — which three would take away.
pub const DEFAULT_MIN_PREFIX_LENGTH: usize = 2;

fn default_min_prefix_length() -> usize {
    DEFAULT_MIN_PREFIX_LENGTH
}

/// Whether a bare `pre*` searches the default fields when an operator says nothing: yes. Its cost
/// is one prefix per default field, and `max_default_fields` bounds how many there are.
fn default_expand_unqualified_prefix() -> bool {
    true
}

/// The default-field cap when an operator sets none.
///
/// Generous on purpose: a handful of text fields is the ordinary schema and even a wide CSV or
/// log import rarely reaches this many. What it stops is the far end of the curve, where one
/// unqualified query costs seconds per shard.
pub const DEFAULT_MAX_DEFAULT_FIELDS: usize = 64;

fn default_max_default_fields() -> usize {
    DEFAULT_MAX_DEFAULT_FIELDS
}

/// The query policy a node runs with when `[security.limits]` says nothing.
pub(crate) fn default_query_policy() -> storage::QueryPolicy {
    McpLimitsConfig::default().query_policy()
}

/// The fan-out bound when an operator sets none.
///
/// Twenty indexes is where one federated call stops being one call: a caller that wants the
/// whole catalogue is asking a different question, and `list_indexes` answers it in one request.
fn default_max_federated_indexes() -> usize {
    cameodb_mcp::DEFAULT_MAX_FEDERATED_INDEXES
}

/// The array ceiling when an operator sets none. See [`cameodb_mcp::DEFAULT_MAX_ARRAY_LIMIT`].
fn default_max_array_limit() -> usize {
    cameodb_mcp::DEFAULT_MAX_ARRAY_LIMIT
}

/// Written out rather than derived, so that a config built in code and one parsed from an
/// absent `[security.limits]` are the same config. A derived `Default` would leave
/// `max_search_limit` and `max_federated_indexes` at zero, which is the one value each of them
/// refuses.
impl Default for McpLimitsConfig {
    fn default() -> Self {
        Self {
            tool_calls_per_minute: 0,
            tool_call_burst: 0,
            write_documents_per_minute: 0,
            write_burst: 0,
            max_search_limit: default_max_search_limit(),
            max_federated_indexes: default_max_federated_indexes(),
            max_array_limit: default_max_array_limit(),
            min_prefix_length: default_min_prefix_length(),
            expand_unqualified_prefix: default_expand_unqualified_prefix(),
            max_default_fields: default_max_default_fields(),
            max_response_bytes: None,
        }
    }
}

impl McpLimitsConfig {
    /// The part of this section that storage applies to every query.
    pub fn query_policy(&self) -> storage::QueryPolicy {
        storage::QueryPolicy {
            min_prefix_length: self.min_prefix_length,
            expand_unqualified_prefix: self.expand_unqualified_prefix,
            max_default_fields: self.max_default_fields,
            // `[search] grep_max_candidates`, set over this where the node starts.
            grep_max_candidates: storage::grep::DEFAULT_GREP_MAX_CANDIDATES,
        }
    }

    /// Whether tool calls and searches are metered.
    pub fn enabled(&self) -> bool {
        self.tool_calls_per_minute > 0
    }

    /// Whether the write surface is metered.
    pub fn writes_metered(&self) -> bool {
        self.write_documents_per_minute > 0
    }

    /// What the tool and search meter is set to.
    fn tool_rate(&self) -> Rate {
        Rate {
            per_minute: self.tool_calls_per_minute,
            burst: self.tool_call_burst,
        }
    }

    /// What the write meter is set to.
    fn write_rate(&self) -> Rate {
        Rate {
            per_minute: self.write_documents_per_minute,
            burst: self.write_burst,
        }
    }
}

/// One allowance: a sustained rate, and how much of it may be spent at once. A `per_minute` of
/// `0` meters nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    pub per_minute: u32,
    pub burst: u32,
}

impl Rate {
    /// Whether it meters anything.
    pub fn enabled(&self) -> bool {
        self.per_minute > 0
    }

    /// Whether this allowance stays within `ceiling` (R12): a ceiling metering nothing holds any
    /// rate; otherwise the rate may be neither unmetered nor faster, nor spend more at once.
    pub fn within(self, ceiling: Rate) -> bool {
        !ceiling.enabled()
            || (self.enabled()
                && self.per_minute <= ceiling.per_minute
                && self.capacity() <= ceiling.capacity())
    }

    /// As a reason names it: `600/min, burst 1200`.
    pub fn describe(self) -> String {
        match (self.per_minute, self.burst) {
            (0, _) => "unmetered".to_string(),
            (rate, 0) => format!("{rate}/min"),
            (rate, burst) => format!("{rate}/min, burst {burst}"),
        }
    }

    /// Bucket capacity in tokens.
    fn capacity(self) -> f64 {
        if self.burst > 0 {
            f64::from(self.burst)
        } else {
            f64::from(self.per_minute)
        }
    }

    /// Tokens added per second.
    fn refill_per_sec(self) -> f64 {
        f64::from(self.per_minute) / 60.0
    }
}

/// The rates a key or a tenant carries (R12): `limits = { … }` in its stanza, taking the rates of
/// `[security.limits]`. A meter left out falls back — a key's to the node's default, a tenant's
/// to no shared bucket. On a key, `0` lifts the meter for that key alone; on a tenant, `0` sets
/// no shared bucket. A burst is set with its rate, and `0` there is one minute's worth.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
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

impl RateLimits {
    /// Whether it sets nothing: what an API caller sends to remove a stanza's limits.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The two meters it sets, refusing a burst written without its rate: it would read as a
    /// limit and change nothing the operator could predict.
    pub fn rates(&self) -> Result<MeterRates, String> {
        let meter = |rate: Option<u32>, burst: Option<u32>, names: (&str, &str)| match (rate, burst)
        {
            (Some(per_minute), burst) => Ok(Some(Rate {
                per_minute,
                burst: burst.unwrap_or(0),
            })),
            (None, Some(_)) => Err(format!(
                "limits sets {} without {}: a burst is set with its rate",
                names.1, names.0
            )),
            (None, None) => Ok(None),
        };
        Ok(MeterRates {
            tools: meter(
                self.tool_calls_per_minute,
                self.tool_call_burst,
                ("tool_calls_per_minute", "tool_call_burst"),
            )?,
            writes: meter(
                self.write_documents_per_minute,
                self.write_burst,
                ("write_documents_per_minute", "write_burst"),
            )?,
        })
    }
}

impl From<MeterRates> for RateLimits {
    /// As a listing shows them: each meter set, its burst only where it is not the default.
    fn from(rates: MeterRates) -> Self {
        let burst = |rate: Option<Rate>| rate.map(|r| r.burst).filter(|b| *b > 0);
        Self {
            tool_calls_per_minute: rates.tools.map(|r| r.per_minute),
            tool_call_burst: burst(rates.tools),
            write_documents_per_minute: rates.writes.map(|r| r.per_minute),
            write_burst: burst(rates.writes),
        }
    }
}

/// What one key or one tenant sets of each meter; `None` sets nothing there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MeterRates {
    pub tools: Option<Rate>,
    pub writes: Option<Rate>,
}

impl MeterRates {
    pub fn is_empty(&self) -> bool {
        self.tools.is_none() && self.writes.is_none()
    }

    /// The first meter of `self` past `ceiling`'s, named with both rates: what a key's limits
    /// are refused for inside its tenant's.
    pub fn first_past(&self, ceiling: &MeterRates) -> Option<String> {
        let past = |name: &str, own: Option<Rate>, cap: Option<Rate>| match (own, cap) {
            (Some(own), Some(cap)) if !own.within(cap) => Some(format!(
                "{name} {} is past {}",
                own.describe(),
                cap.describe()
            )),
            _ => None,
        };
        past("tool calls", self.tools, ceiling.tools)
            .or_else(|| past("writes", self.writes, ceiling.writes))
    }
}

/// The rates a key's requests are charged against: its own, and its tenant's shared bucket.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallerRates {
    pub key: MeterRates,
    /// The tenant, and its rates, when it sets any.
    pub tenant: Option<(String, MeterRates)>,
}

/// How the limiter finds a key's rates: the live key ring, which a reload swaps.
pub type RateLookup = std::sync::Arc<dyn Fn(&str) -> Option<CallerRates> + Send + Sync>;

/// Who a request is metered as, decided once at the gate.
///
/// The distinction the limiter needs is not "authenticated or not" but "what bounds the number
/// of buckets this kind of caller can create" — one per issued key, one per address group, or
/// the single bucket left for a caller nothing tells apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Caller {
    /// Authenticated as this `key_id`.
    Key(String),
    /// No key, but the socket says where from.
    Address(IpAddr),
    /// Neither. Nothing distinguishes this caller from any other.
    Unattributed,
}

impl Caller {
    /// The subject for a request, preferring the key: an address is a fallback, not a second
    /// dimension. Two keys behind one NAT are two tenants, and metering them as one would
    /// make an operator's own key allocation meaningless.
    pub fn of(key_id: Option<String>, peer: Option<IpAddr>) -> Self {
        match (key_id, peer) {
            (Some(key_id), _) => Caller::Key(key_id),
            (None, Some(ip)) => Caller::Address(ip),
            (None, None) => Caller::Unattributed,
        }
    }
}

/// One caller's bucket.
#[derive(Debug)]
struct Bucket {
    tokens: f64,
    last: Instant,
    /// The rate it was last charged at, by which it has refilled since.
    rate: Rate,
}

impl Bucket {
    /// A caller met for the first time starts with a full allowance rather than an empty one —
    /// otherwise turning the limiter on would refuse everyone's first call.
    fn full(rate: Rate, now: Instant) -> Self {
        Self {
            tokens: rate.capacity(),
            last: now,
            rate,
        }
    }

    /// Bring it up to `now` at `rate`, which may have changed since its last charge.
    fn refill(&mut self, rate: Rate, now: Instant) {
        self.tokens = self.refilled(rate.capacity(), rate.refill_per_sec(), now);
        self.last = now;
        self.rate = rate;
    }

    /// Whether it has refilled: an absent bucket admits exactly what this one does.
    fn is_full(&self, now: Instant) -> bool {
        let capacity = self.rate.capacity();
        self.refilled(capacity, self.rate.refill_per_sec(), now) >= capacity
    }

    /// What this bucket holds at `now`, capped at capacity — an idle caller gets a full
    /// bucket, not an unbounded credit for the time it was away.
    fn refilled(&self, capacity: f64, refill: f64, now: Instant) -> f64 {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        (self.tokens + elapsed * refill).min(capacity)
    }
}

/// The bucket used when nothing identifies the caller.
const UNIDENTIFIED: &str = "<unidentified>";

/// How many address groups one meter will track at once.
///
/// The per-address bucket exists so that one anonymous client cannot spend everybody's
/// allowance; it must not become a way to spend the node's memory instead. Past this many
/// groups, buckets that have refilled to capacity are dropped — a full bucket and an absent
/// one admit exactly the same next request, so dropping one gives nobody a token they had not
/// already earned — and if every tracked group is still spending, further addresses share the
/// [`UNIDENTIFIED`] bucket. That is the behaviour this node had before there were per-address
/// buckets at all, so the worst case under an address flood is no worse than the old floor.
const MAX_ANONYMOUS_BUCKETS: usize = 4_096;

/// How many buckets of keys, or of tenants, a meter holds before it looks for ones to drop.
///
/// Every key in force may have one, so this is no bound on them. But a key revoked leaves its
/// bucket behind, and a service that mints a key per session and revokes it after would add one
/// for each, for as long as the node runs.
const KEPT_KEY_BUCKETS: usize = 1_024;

/// Buckets by name, those of names no longer in use dropped as new ones come.
#[derive(Debug)]
struct Named {
    buckets: HashMap<String, Bucket>,
    /// The size at which full buckets are looked for next: twice what the last look left, so
    /// its cost is spread over the names added since.
    prune_at: usize,
}

impl Default for Named {
    fn default() -> Self {
        Self {
            buckets: HashMap::new(),
            prune_at: KEPT_KEY_BUCKETS,
        }
    }
}

impl Named {
    /// The bucket of `name`, created full if there is none.
    fn bucket(&mut self, name: &str, rate: Rate, now: Instant) -> &mut Bucket {
        if self.buckets.len() >= self.prune_at && !self.buckets.contains_key(name) {
            self.buckets.retain(|_, bucket| !bucket.is_full(now));
            self.prune_at = (self.buckets.len() * 2).max(KEPT_KEY_BUCKETS);
        }
        self.buckets
            .entry(name.to_string())
            .or_insert_with(|| Bucket::full(rate, now))
    }
}

/// Every bucket one meter holds.
#[derive(Debug, Default)]
struct Buckets {
    /// Keyed by `key_id`, plus [`UNIDENTIFIED`]. Bounded by the keys in force and those that
    /// spent lately: see [`KEPT_KEY_BUCKETS`].
    keyed: Named,
    /// Keyed by address group. Bounded by [`MAX_ANONYMOUS_BUCKETS`].
    anon: HashMap<String, Bucket>,
    /// One per tenant that sets a rate, shared by its keys (R12). Bounded as the keys' are.
    tenants: Named,
}

/// Which map a caller's bucket lives in, once the decision has been made.
///
/// Separated from taking the bucket out so that each arm below borrows one map once. Deciding
/// and borrowing in the same expression is the shape the borrow checker refuses, and working
/// around it with a lookup per arm would hash the same key twice.
#[derive(Clone)]
enum Slot {
    Keyed(String),
    Anon(String),
}

impl Buckets {
    /// Where this caller's bucket belongs, making room for it if that is possible and falling
    /// back to the shared bucket if it is not.
    fn slot_for(&mut self, caller: &Caller, now: Instant) -> Slot {
        match caller {
            Caller::Key(key_id) => Slot::Keyed(key_id.clone()),
            Caller::Unattributed => Slot::Keyed(UNIDENTIFIED.to_string()),
            Caller::Address(ip) => {
                let group = address_group(*ip);
                if self.anon.contains_key(&group) {
                    return Slot::Anon(group);
                }
                if self.anon.len() >= MAX_ANONYMOUS_BUCKETS {
                    self.drop_full_anonymous(now);
                }
                if self.anon.len() >= MAX_ANONYMOUS_BUCKETS {
                    Slot::Keyed(UNIDENTIFIED.to_string())
                } else {
                    Slot::Anon(group)
                }
            }
        }
    }

    /// Forget every anonymous caller whose bucket has refilled to capacity.
    ///
    /// Nothing is given away: the caller this frees space from would have been admitted by its
    /// own full bucket, and is admitted by the fresh one it gets on its next request.
    fn drop_full_anonymous(&mut self, now: Instant) {
        self.anon.retain(|_, bucket| !bucket.is_full(now));
    }

    /// The bucket itself, created full if this is the first time the caller has been seen.
    fn bucket(&mut self, slot: Slot, rate: Rate, now: Instant) -> &mut Bucket {
        match slot {
            Slot::Keyed(key) => self.keyed.bucket(&key, rate, now),
            Slot::Anon(group) => self
                .anon
                .entry(group)
                .or_insert_with(|| Bucket::full(rate, now)),
        }
    }
}

/// The unit an anonymous bucket is kept per.
///
/// One address for IPv4. The /64 for IPv6, because a single host is routinely handed a whole
/// one: metering per address there would let one machine mint 2^64 buckets, which is the
/// unbounded-map problem that keying by `key_id` exists to avoid. An IPv4-mapped address folds
/// back to its IPv4 form, so a dual-stack listener does not hand the same caller two buckets.
fn address_group(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => {
                let s = v6.segments();
                format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
            }
        },
    }
}

/// One allowance and the buckets that account for it.
#[derive(Debug)]
struct Meter {
    /// The node's default: what a caller with no rate of its own is charged against.
    rate: Rate,
    buckets: Mutex<Buckets>,
}

/// One request's charge on one meter: the caller's own rate, and its tenant's when it sets one.
#[derive(Clone, Copy)]
struct Charge<'a> {
    own: Rate,
    tenant: Option<(&'a str, Rate)>,
}

impl Meter {
    fn new(rate: Rate) -> Self {
        Self {
            rate,
            buckets: Mutex::new(Buckets::default()),
        }
    }

    /// The node's default alone: a caller with no rate of its own and no tenant's.
    fn default_charge(&self) -> Charge<'static> {
        Charge {
            own: self.rate,
            tenant: None,
        }
    }

    #[cfg(test)]
    fn check_at(&self, caller: &Caller, cost: u32, now: Instant) -> Verdict {
        self.check_charge(caller, self.default_charge(), cost, now)
    }

    /// Spend `cost` from the caller's own bucket and its tenant's, both or neither (R12): a
    /// tenant's keys share one allowance, and a key's own rate divides it among them. Refused
    /// with the longer of the two waits, so obeying it is enough for both.
    fn check_charge(
        &self,
        caller: &Caller,
        charge: Charge<'_>,
        cost: u32,
        now: Instant,
    ) -> Verdict {
        let tenant = charge.tenant.filter(|(_, rate)| rate.enabled());
        if !charge.own.enabled() && tenant.is_none() {
            return Verdict::Allow;
        }
        // A cost above a bucket's whole capacity would never be affordable, and the caller
        // would be refused forever with a retry time that never comes true. Spending the
        // bucket dry is the honest charge: it is everything the caller has.
        let cost_in = |rate: Rate| f64::from(cost.max(1)).min(rate.capacity());

        // A poisoned lock here must not take the node down, and must not silently stop
        // enforcing either. Recovering the guard keeps the limiter working: the data behind
        // it is a set of counters, and a torn counter costs at most one call's accuracy.
        let mut buckets = self
            .buckets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let mut wait: f64 = 0.0;
        let mut own_slot = None;
        if charge.own.enabled() {
            let slot = buckets.slot_for(caller, now);
            let bucket = buckets.bucket(slot.clone(), charge.own, now);
            bucket.refill(charge.own, now);
            wait = wait.max(shortfall(
                bucket.tokens,
                cost_in(charge.own),
                charge.own.refill_per_sec(),
            ));
            own_slot = Some(slot);
        }
        if let Some((name, rate)) = tenant {
            let bucket = buckets.tenants.bucket(name, rate, now);
            bucket.refill(rate, now);
            wait = wait.max(shortfall(
                bucket.tokens,
                cost_in(rate),
                rate.refill_per_sec(),
            ));
        }
        if wait > 0.0 {
            return Verdict::Deny {
                retry_after_secs: wait.ceil().max(1.0) as u64,
            };
        }
        if let Some(slot) = own_slot {
            let bucket = buckets.bucket(slot, charge.own, now);
            bucket.tokens -= cost_in(charge.own);
        }
        if let Some((name, rate)) = tenant
            && let Some(bucket) = buckets.tenants.buckets.get_mut(name)
        {
            bucket.tokens -= cost_in(rate);
        }
        Verdict::Allow
    }

    /// Give back what an admitted `charged` did not use: `check_charge` took `charged` — capped
    /// at each bucket's capacity, as it caps it — and the work came to `used`. Each bucket
    /// refills by its difference, never past capacity.
    ///
    /// For the one route whose cost is not known until it has run. A delete by query is
    /// admitted on what it matched, so the gate is the one every write meets — a caller needs
    /// the tokens for what it asks to delete, up to everything the bucket holds — and then
    /// pays only for what it deleted, which its budget may have cut short. Nothing is given
    /// back when the work failed: the caller is not told what it removed, so it pays for the
    /// whole of what it was admitted to.
    fn refund_unused_at(
        &self,
        caller: &Caller,
        charge: Charge<'_>,
        charged: u32,
        used: u32,
        now: Instant,
    ) {
        let tenant = charge.tenant.filter(|(_, rate)| rate.enabled());
        if !charge.own.enabled() && tenant.is_none() {
            return;
        }
        // What `check_charge` actually took for `charged`, not `charged` itself.
        let unused = |rate: Rate| {
            let taken = f64::from(charged.max(1)).min(rate.capacity());
            (taken - f64::from(used)).max(0.0)
        };
        let mut buckets = self
            .buckets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if charge.own.enabled() && unused(charge.own) > 0.0 {
            let slot = buckets.slot_for(caller, now);
            let bucket = buckets.bucket(slot, charge.own, now);
            bucket.refill(charge.own, now);
            bucket.tokens = (bucket.tokens + unused(charge.own)).min(charge.own.capacity());
        }
        if let Some((name, rate)) = tenant
            && unused(rate) > 0.0
            && let Some(bucket) = buckets.tenants.buckets.get_mut(name)
        {
            bucket.refill(rate, now);
            bucket.tokens = (bucket.tokens + unused(rate)).min(rate.capacity());
        }
    }
}

/// Seconds until a bucket holding `tokens` can pay `cost`; `0` when it already can.
fn shortfall(tokens: f64, cost: f64, refill: f64) -> f64 {
    if tokens >= cost {
        0.0
    } else if refill > 0.0 {
        (cost - tokens) / refill
    } else {
        1.0
    }
}

/// Outcome of asking to spend tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// Refused; seconds until the asked-for tokens are available again, rounded up so a caller
    /// that obeys it succeeds rather than arriving a hair early and being refused twice.
    Deny {
        retry_after_secs: u64,
    },
}

/// Both meters: what a caller may ask of this node, and what it may write to it.
pub struct RateLimiter {
    tools: Meter,
    writes: Meter,
    /// A key's own rates and its tenant's, looked up per request in the live key ring (R12).
    /// `None` charges every caller the node's defaults.
    rates: Option<RateLookup>,
}

impl std::fmt::Debug for RateLimiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RateLimiter")
            .field("tools", &self.tools)
            .field("writes", &self.writes)
            .field("rates", &self.rates.is_some())
            .finish()
    }
}

impl RateLimiter {
    pub fn new(config: McpLimitsConfig) -> Self {
        Self {
            tools: Meter::new(config.tool_rate()),
            writes: Meter::new(config.write_rate()),
            rates: None,
        }
    }

    /// Charge keys their own rates and their tenants', as `lookup` finds them (R12).
    pub fn with_key_rates(mut self, lookup: RateLookup) -> Self {
        self.rates = Some(lookup);
        self
    }

    /// The node's defaults, `[security.limits]`: what a key with no rate of its own is charged.
    pub fn defaults(&self) -> MeterRates {
        MeterRates {
            tools: Some(self.tools.rate),
            writes: Some(self.writes.rate),
        }
    }

    fn caller_rates(&self, caller: &Caller) -> Option<CallerRates> {
        match (caller, &self.rates) {
            (Caller::Key(key_id), Some(lookup)) => lookup(key_id),
            _ => None,
        }
    }

    /// The charge on one meter: the key's own rate where it sets one, else the node's, and
    /// its tenant's where that sets one.
    fn charge<'a>(
        meter: &Meter,
        rates: Option<&'a CallerRates>,
        pick: fn(&MeterRates) -> Option<Rate>,
    ) -> Charge<'a> {
        let Some(rates) = rates else {
            return meter.default_charge();
        };
        Charge {
            own: pick(&rates.key).unwrap_or(meter.rate),
            tenant: rates
                .tenant
                .as_ref()
                .and_then(|(name, tenant)| pick(tenant).map(|rate| (name.as_str(), rate))),
        }
    }

    /// Spend `cost` tool-call tokens, or report how long to wait.
    ///
    /// The cost is what the call asks the node to do — a federated search over five indexes is
    /// five searches — so that the budget measures work rather than requests.
    pub fn check(&self, caller: &Caller, cost: u32) -> Verdict {
        let rates = self.caller_rates(caller);
        let charge = Self::charge(&self.tools, rates.as_ref(), |m| m.tools);
        self.tools
            .check_charge(caller, charge, cost, Instant::now())
    }

    /// Spend `documents` write tokens, or report how long to wait.
    ///
    /// Charged against a separate allowance from [`RateLimiter::check`], and in a different
    /// unit: see `write_documents_per_minute`.
    pub fn check_write(&self, caller: &Caller, documents: u32) -> Verdict {
        let rates = self.caller_rates(caller);
        let charge = Self::charge(&self.writes, rates.as_ref(), |m| m.writes);
        self.writes
            .check_charge(caller, charge, documents, Instant::now())
    }

    /// Give back the part of an admitted write charge the work did not use — see
    /// `Meter::refund_unused_at`.
    pub fn refund_unused_write(&self, caller: &Caller, charged: u32, written: u32) {
        let rates = self.caller_rates(caller);
        let charge = Self::charge(&self.writes, rates.as_ref(), |m| m.writes);
        self.writes
            .refund_unused_at(caller, charge, charged, written, Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::time::Duration;

    fn limiter(per_minute: u32, burst: u32) -> RateLimiter {
        RateLimiter::new(McpLimitsConfig {
            tool_calls_per_minute: per_minute,
            tool_call_burst: burst,
            ..Default::default()
        })
    }

    fn write_limiter(per_minute: u32, burst: u32) -> RateLimiter {
        RateLimiter::new(McpLimitsConfig {
            write_documents_per_minute: per_minute,
            write_burst: burst,
            ..Default::default()
        })
    }

    fn key(id: &str) -> Caller {
        Caller::Key(id.to_string())
    }

    fn v4(a: u8, b: u8, c: u8, d: u8) -> Caller {
        Caller::Address(IpAddr::V4(Ipv4Addr::new(a, b, c, d)))
    }

    /// The tool meter, against a caller-supplied clock so refill can be tested without sleeping.
    fn tool_check(limiter: &RateLimiter, caller: &Caller, cost: u32, now: Instant) -> Verdict {
        limiter.tools.check_at(caller, cost, now)
    }

    /// The default has to be inert. An upgrade that quietly started refusing an agent's
    /// calls would be indistinguishable, from the agent's side, from the node breaking.
    #[test]
    fn a_limiter_with_no_configured_rate_allows_everything() {
        let limiter = limiter(0, 0);
        for _ in 0..1_000 {
            assert_eq!(limiter.check(&key("k1"), 1), Verdict::Allow);
        }
    }

    /// The burst is spendable at once, and the call after it is refused — that is the whole
    /// contract of a bucket, as opposed to a fixed window that would refuse mid-burst.
    #[test]
    fn a_caller_may_spend_its_burst_and_is_then_refused() {
        let limiter = limiter(60, 5);
        let start = Instant::now();
        for i in 0..5 {
            assert_eq!(
                tool_check(&limiter, &key("k1"), 1, start),
                Verdict::Allow,
                "call {i} is within the burst"
            );
        }
        assert!(
            matches!(
                tool_check(&limiter, &key("k1"), 1, start),
                Verdict::Deny { retry_after_secs } if retry_after_secs >= 1
            ),
            "the call past the burst should be refused with a wait"
        );
    }

    /// A call that costs five spends five, so a budget measures work rather than requests.
    ///
    /// Without this, one authorized federated search buys as many index searches as the caller
    /// cares to name, and the per-key budget bounds nothing that matters.
    #[test]
    fn a_call_spends_what_it_costs() {
        let limiter = limiter(60, 10);
        let start = Instant::now();
        assert_eq!(tool_check(&limiter, &key("k1"), 5, start), Verdict::Allow);
        assert_eq!(tool_check(&limiter, &key("k1"), 5, start), Verdict::Allow);
        assert!(
            matches!(
                tool_check(&limiter, &key("k1"), 1, start),
                Verdict::Deny { retry_after_secs } if retry_after_secs >= 1
            ),
            "ten tokens spent on two calls should leave nothing for a third"
        );
    }

    /// A cost larger than the whole bucket empties it rather than being unaffordable forever.
    ///
    /// The alternative is a caller refused permanently, told each time to wait a number of
    /// seconds that will never be enough — a limiter that cannot be satisfied is a limiter
    /// that lies.
    #[test]
    fn a_cost_above_the_whole_budget_spends_the_budget() {
        let limiter = limiter(60, 3);
        let start = Instant::now();
        assert_eq!(
            tool_check(&limiter, &key("k1"), 100, start),
            Verdict::Allow,
            "a full bucket should afford a cost it cannot hold"
        );
        assert!(
            matches!(
                tool_check(&limiter, &key("k1"), 1, start),
                Verdict::Deny { .. }
            ),
            "and the bucket should now be empty"
        );
    }

    /// Waiting the advertised time has to actually work. A `retry_after` a caller obeys and
    /// is still refused for trains agents to ignore it.
    #[test]
    fn waiting_the_advertised_time_earns_another_call() {
        let limiter = limiter(60, 1);
        let start = Instant::now();
        assert_eq!(tool_check(&limiter, &key("k1"), 1, start), Verdict::Allow);

        let Verdict::Deny { retry_after_secs } = tool_check(&limiter, &key("k1"), 1, start) else {
            panic!("the second immediate call should be refused");
        };
        let later = start + Duration::from_secs(retry_after_secs);
        assert_eq!(
            tool_check(&limiter, &key("k1"), 1, later),
            Verdict::Allow,
            "obeying retry_after should be enough"
        );
    }

    /// One key exhausting its allowance must not refuse another. Shared buckets would make
    /// a single noisy agent an outage for every other consumer of the node.
    #[test]
    fn one_callers_exhaustion_does_not_refuse_another() {
        let limiter = limiter(60, 2);
        let start = Instant::now();
        for _ in 0..2 {
            assert_eq!(
                tool_check(&limiter, &key("noisy"), 1, start),
                Verdict::Allow
            );
        }
        assert!(matches!(
            tool_check(&limiter, &key("noisy"), 1, start),
            Verdict::Deny { .. }
        ));
        assert_eq!(
            tool_check(&limiter, &key("quiet"), 1, start),
            Verdict::Allow,
            "a different key has its own bucket"
        );
    }

    /// An idle caller comes back to a full bucket, not to credit for every minute it was
    /// away — otherwise a limiter is only a delay, and a long-idle agent could spend an
    /// unbounded burst in one go.
    #[test]
    fn an_idle_caller_refills_to_capacity_and_no_further() {
        let limiter = limiter(60, 3);
        let start = Instant::now();
        for _ in 0..3 {
            assert_eq!(tool_check(&limiter, &key("k1"), 1, start), Verdict::Allow);
        }
        // Away for an hour: at 60/minute that is 3 600 tokens of notional credit.
        let much_later = start + Duration::from_secs(3_600);
        for i in 0..3 {
            assert_eq!(
                tool_check(&limiter, &key("k1"), 1, much_later),
                Verdict::Allow,
                "refilled token {i}"
            );
        }
        assert!(
            matches!(
                tool_check(&limiter, &key("k1"), 1, much_later),
                Verdict::Deny { .. }
            ),
            "an hour idle should restore the burst, not more than the burst"
        );
    }

    /// Burst defaults to a minute's worth rather than to zero, which would otherwise mean
    /// "configured a rate, refused everything".
    #[test]
    fn an_unset_burst_means_one_minutes_allowance() {
        let limiter = limiter(10, 0);
        let start = Instant::now();
        for i in 0..10 {
            assert_eq!(
                tool_check(&limiter, &key("k1"), 1, start),
                Verdict::Allow,
                "call {i} inside the implied burst"
            );
        }
        assert!(matches!(
            tool_check(&limiter, &key("k1"), 1, start),
            Verdict::Deny { .. }
        ));
    }

    /// C8's second half: one anonymous client spending its allowance must not refuse the next.
    ///
    /// With one shared bucket, the node with `[security]` off — which is the default, and the
    /// configuration an exposed node is most likely to be running — hands the whole budget to
    /// whoever asks first.
    #[test]
    fn two_anonymous_callers_do_not_share_a_bucket() {
        let limiter = limiter(60, 2);
        let start = Instant::now();
        for _ in 0..2 {
            assert_eq!(
                tool_check(&limiter, &v4(10, 0, 0, 1), 1, start),
                Verdict::Allow
            );
        }
        assert!(matches!(
            tool_check(&limiter, &v4(10, 0, 0, 1), 1, start),
            Verdict::Deny { .. }
        ));
        assert_eq!(
            tool_check(&limiter, &v4(10, 0, 0, 2), 1, start),
            Verdict::Allow,
            "a different address has its own bucket"
        );
    }

    /// A caller with no address at all still gets metered, and shares the one bucket left.
    #[test]
    fn callers_nothing_tells_apart_share_the_one_bucket() {
        let limiter = limiter(60, 2);
        let start = Instant::now();
        for _ in 0..2 {
            assert_eq!(
                tool_check(&limiter, &Caller::Unattributed, 1, start),
                Verdict::Allow
            );
        }
        assert!(matches!(
            tool_check(&limiter, &Caller::Unattributed, 1, start),
            Verdict::Deny { .. }
        ));
    }

    /// The per-address map must not be a memory lever. Past its bound, buckets that have
    /// refilled are dropped and anything further shares the unidentified bucket — so the
    /// map stays bounded no matter how many addresses arrive.
    #[test]
    fn the_anonymous_bucket_map_is_bounded() {
        let limiter = limiter(60, 2);
        let start = Instant::now();
        // Every one of these spends its whole bucket, so none of them can be dropped as full.
        for i in 0..(MAX_ANONYMOUS_BUCKETS + 5_000) as u32 {
            let caller = Caller::Address(IpAddr::V4(Ipv4Addr::from(i)));
            for _ in 0..2 {
                tool_check(&limiter, &caller, 1, start);
            }
        }
        let held = limiter
            .tools
            .buckets
            .lock()
            .expect("the limiter's own lock")
            .anon
            .len();
        assert!(
            held <= MAX_ANONYMOUS_BUCKETS,
            "the anonymous map held {held} buckets, over its {MAX_ANONYMOUS_BUCKETS} bound"
        );
    }

    /// Keys minted and revoked one after another do not add up: the bucket of a key that has
    /// spent nothing for a while goes, and one still owing stays, so nobody gets an allowance
    /// back by it.
    #[test]
    fn buckets_of_keys_no_longer_used_are_dropped() {
        let limiter = limiter(60, 2);
        let start = Instant::now();
        let owing = Caller::Key("owing".to_string());
        let mut now = start;
        for n in 0..(KEPT_KEY_BUCKETS * 5) {
            // One a second: each refills its two tokens two seconds after it spent them.
            now = start + Duration::from_secs(n as u64);
            let session = Caller::Key(format!("session-{n}"));
            for _ in 0..2 {
                assert_eq!(tool_check(&limiter, &session, 1, now), Verdict::Allow);
            }
            // Never idle long enough to refill.
            tool_check(&limiter, &owing, 2, now);
        }
        let held = limiter
            .tools
            .buckets
            .lock()
            .expect("the limiter's own lock")
            .keyed
            .buckets
            .len();
        assert!(held <= KEPT_KEY_BUCKETS + 1, "{held} buckets held");
        assert!(
            matches!(tool_check(&limiter, &owing, 2, now), Verdict::Deny { .. }),
            "a key that spent its allowance did not get it back"
        );
    }

    /// A full bucket is the one thing safe to forget: the caller it belonged to is admitted
    /// by the fresh bucket it gets next time, exactly as it would have been by the old one.
    #[test]
    fn room_is_made_by_forgetting_callers_that_owe_nothing() {
        let limiter = limiter(60, 2);
        let start = Instant::now();
        for i in 0..MAX_ANONYMOUS_BUCKETS as u32 {
            tool_check(
                &limiter,
                &Caller::Address(IpAddr::V4(Ipv4Addr::from(i))),
                1,
                start,
            );
        }
        // A minute later every one of those has refilled, so the newcomer gets a bucket of its
        // own rather than being pushed into the shared one.
        let later = start + Duration::from_secs(60);
        let newcomer = v4(203, 0, 113, 7);
        for _ in 0..2 {
            assert_eq!(tool_check(&limiter, &newcomer, 1, later), Verdict::Allow);
        }
        assert!(
            matches!(
                tool_check(&limiter, &newcomer, 1, later),
                Verdict::Deny { .. }
            ),
            "the newcomer should be metered in a bucket of its own"
        );
        assert_eq!(
            tool_check(&limiter, &Caller::Unattributed, 1, later),
            Verdict::Allow,
            "and the shared bucket should be untouched by it"
        );
    }

    /// A host is routinely given a whole /64, so the prefix is the tenant — not the address.
    #[test]
    fn one_ipv6_prefix_is_one_bucket() {
        let limiter = limiter(60, 2);
        let start = Instant::now();
        let first = Caller::Address(IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 1, 0, 0, 0, 1)));
        let second = Caller::Address(IpAddr::V6(Ipv6Addr::new(
            0x2001, 0xdb8, 0, 1, 0xdead, 0xbeef, 0, 2,
        )));
        let elsewhere = Caller::Address(IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 2, 0, 0, 0, 1)));

        assert_eq!(tool_check(&limiter, &first, 1, start), Verdict::Allow);
        assert_eq!(tool_check(&limiter, &second, 1, start), Verdict::Allow);
        assert!(
            matches!(
                tool_check(&limiter, &second, 1, start),
                Verdict::Deny { .. }
            ),
            "two addresses in one /64 should share one allowance"
        );
        assert_eq!(
            tool_check(&limiter, &elsewhere, 1, start),
            Verdict::Allow,
            "a different /64 is a different caller"
        );
    }

    /// A dual-stack listener reports an IPv4 client as `::ffff:a.b.c.d`. That must be the same
    /// bucket as the plain form, or a caller gets two allowances by reconnecting.
    #[test]
    fn an_ipv4_mapped_address_is_the_same_caller() {
        let limiter = limiter(60, 1);
        let start = Instant::now();
        let mapped = Caller::Address(IpAddr::V6(Ipv4Addr::new(198, 51, 100, 4).to_ipv6_mapped()));
        assert_eq!(
            tool_check(&limiter, &v4(198, 51, 100, 4), 1, start),
            Verdict::Allow
        );
        assert!(
            matches!(
                tool_check(&limiter, &mapped, 1, start),
                Verdict::Deny { .. }
            ),
            "the mapped form must not buy a second bucket"
        );
    }

    /// The two meters are separate budgets. An agent that has spent its searches must still be
    /// able to write, and an import must not consume the allowance searches are metered by.
    #[test]
    fn writes_and_tool_calls_are_metered_separately() {
        let limiter = RateLimiter::new(McpLimitsConfig {
            tool_calls_per_minute: 60,
            tool_call_burst: 1,
            write_documents_per_minute: 60,
            write_burst: 1,
            ..Default::default()
        });
        assert_eq!(limiter.check(&key("k1"), 1), Verdict::Allow);
        assert!(matches!(limiter.check(&key("k1"), 1), Verdict::Deny { .. }));
        assert_eq!(
            limiter.check_write(&key("k1"), 1),
            Verdict::Allow,
            "a spent search budget must not refuse a write"
        );
    }

    /// The write meter counts documents, so a bulk request costs what it asks the node to index.
    ///
    /// This is the whole reason the write surface has a meter of its own: charging one token per
    /// request would let `_bulk` carry a thousand documents for the price of a single write.
    #[test]
    fn a_bulk_write_is_charged_per_document() {
        let limiter = write_limiter(600, 100);
        assert_eq!(limiter.check_write(&key("k1"), 60), Verdict::Allow);
        assert_eq!(limiter.check_write(&key("k1"), 40), Verdict::Allow);
        assert!(
            matches!(limiter.check_write(&key("k1"), 1), Verdict::Deny { .. }),
            "a hundred documents should spend a hundred-document burst"
        );
    }

    /// Writes are unmetered unless an operator sets a write rate. Falling back to the tool rate
    /// would make an upgrade start refusing ingest for everyone who had metered tool calls.
    #[test]
    fn a_tool_rate_alone_does_not_meter_writes() {
        let limiter = limiter(1, 1);
        assert_eq!(limiter.check(&key("k1"), 1), Verdict::Allow);
        assert!(matches!(limiter.check(&key("k1"), 1), Verdict::Deny { .. }));
        for _ in 0..1_000 {
            assert_eq!(limiter.check_write(&key("k1"), 5_000), Verdict::Allow);
        }
    }

    /// A delete by query is admitted on what it matched — the gate every write meets — and
    /// gets back what it did not delete. Charging the match outright billed a delete its
    /// budget cut short for documents still there, and the request continuing it for them
    /// again; admitting on a one-token probe let a caller with one token left delete without
    /// limit.
    #[test]
    fn a_delete_by_query_is_admitted_on_its_match_and_charged_what_it_deleted() {
        let limiter = write_limiter(600, 100);

        // Admitted on the match: a caller without the tokens for it is refused.
        let k1 = key("k1");
        assert_eq!(limiter.check_write(&k1, 99), Verdict::Allow);
        assert!(
            matches!(limiter.check_write(&k1, 80), Verdict::Deny { .. }),
            "one token left must not admit a delete of eighty"
        );

        // Admitted on 80, deleted 30: 50 come back, so seventy remain.
        let k2 = key("k2");
        assert_eq!(limiter.check_write(&k2, 80), Verdict::Allow);
        limiter.refund_unused_write(&k2, 80, 30);
        assert_eq!(
            limiter.check_write(&k2, 70),
            Verdict::Allow,
            "thirty charged of a hundred should leave seventy"
        );
        assert!(matches!(limiter.check_write(&k2, 1), Verdict::Deny { .. }));

        // A match past capacity was charged the capacity; deleting less than that gives back
        // the difference from what was taken, not from the match.
        let k3 = key("k3");
        assert_eq!(limiter.check_write(&k3, 5_000), Verdict::Allow);
        limiter.refund_unused_write(&k3, 5_000, 40);
        assert_eq!(limiter.check_write(&k3, 60), Verdict::Allow);
        assert!(
            matches!(limiter.check_write(&k3, 1), Verdict::Deny { .. }),
            "forty deleted of a hundred taken leaves sixty, not more"
        );

        // Deleting more than was taken — a match past capacity — gives nothing back, and
        // nothing is ever refunded past capacity.
        let k4 = key("k4");
        assert_eq!(limiter.check_write(&k4, 5_000), Verdict::Allow);
        limiter.refund_unused_write(&k4, 5_000, 5_000);
        assert!(matches!(limiter.check_write(&k4, 1), Verdict::Deny { .. }));
        let k5 = key("k5");
        limiter.refund_unused_write(&k5, 50, 0);
        assert!(
            matches!(limiter.check_write(&k5, 101), Verdict::Allow),
            "a cost past capacity takes the bucket; the bucket was full, not overfull"
        );
        assert!(matches!(limiter.check_write(&k5, 1), Verdict::Deny { .. }));
    }

    /// A limiter whose key rates come from a table the test changes, as a reload changes the
    /// key ring.
    fn rated_limiter(
        defaults: McpLimitsConfig,
    ) -> (
        RateLimiter,
        std::sync::Arc<Mutex<HashMap<String, CallerRates>>>,
    ) {
        let table: std::sync::Arc<Mutex<HashMap<String, CallerRates>>> = Default::default();
        let lookup = {
            let table = std::sync::Arc::clone(&table);
            std::sync::Arc::new(move |key_id: &str| table.lock().unwrap().get(key_id).cloned())
        };
        (RateLimiter::new(defaults).with_key_rates(lookup), table)
    }

    fn writes(per_minute: u32, burst: u32) -> MeterRates {
        MeterRates {
            tools: None,
            writes: Some(Rate { per_minute, burst }),
        }
    }

    /// R12: a key's own rate replaces the node's default for that key alone — above it for an
    /// ingestion key, below it for a person's, `0` lifting it — and a key with none keeps the
    /// default.
    #[test]
    fn a_keys_own_rate_replaces_the_default_for_that_key() {
        let (limiter, table) = rated_limiter(McpLimitsConfig {
            write_documents_per_minute: 600,
            write_burst: 100,
            ..Default::default()
        });
        let own = |rates: MeterRates| CallerRates {
            key: rates,
            tenant: None,
        };
        {
            let mut table = table.lock().unwrap();
            table.insert("sync".into(), own(writes(60_000, 10_000)));
            table.insert("person".into(), own(writes(60, 10)));
            table.insert("free".into(), own(writes(0, 0)));
        }
        assert_eq!(limiter.check_write(&key("sync"), 5_000), Verdict::Allow);
        assert_eq!(limiter.check_write(&key("sync"), 5_000), Verdict::Allow);
        assert!(matches!(
            limiter.check_write(&key("sync"), 1),
            Verdict::Deny { .. }
        ));
        assert_eq!(limiter.check_write(&key("person"), 10), Verdict::Allow);
        assert!(matches!(
            limiter.check_write(&key("person"), 1),
            Verdict::Deny { .. }
        ));
        for _ in 0..10 {
            assert_eq!(limiter.check_write(&key("free"), 5_000), Verdict::Allow);
        }
        assert_eq!(limiter.check_write(&key("other"), 100), Verdict::Allow);
        assert!(matches!(
            limiter.check_write(&key("other"), 1),
            Verdict::Deny { .. }
        ));
        assert_eq!(
            limiter.defaults().writes,
            Some(Rate {
                per_minute: 600,
                burst: 100
            })
        );
    }

    /// R12: a tenant's keys share one bucket, so minting keys multiplies nothing. A charge one
    /// of the two buckets cannot pay takes from neither, and the wait is the longer one.
    #[test]
    fn a_tenants_keys_share_one_bucket_and_a_refusal_takes_from_neither() {
        let (limiter, table) = rated_limiter(McpLimitsConfig::default());
        let member = |own: MeterRates| CallerRates {
            key: own,
            tenant: Some(("acme".to_string(), writes(600, 100))),
        };
        {
            let mut table = table.lock().unwrap();
            table.insert("ana".into(), member(MeterRates::default()));
            table.insert("bo".into(), member(writes(60, 30)));
        }
        let now = Instant::now();
        let spend = |id: &str, cost: u32, at: Instant| {
            let rates = limiter.caller_rates(&key(id));
            let charge = RateLimiter::charge(&limiter.writes, rates.as_ref(), |m| m.writes);
            limiter.writes.check_charge(&key(id), charge, cost, at)
        };
        let refund = |id: &str, charged: u32, at: Instant| {
            let rates = limiter.caller_rates(&key(id));
            let charge = RateLimiter::charge(&limiter.writes, rates.as_ref(), |m| m.writes);
            limiter
                .writes
                .refund_unused_at(&key(id), charge, charged, 0, at)
        };
        assert_eq!(spend("ana", 80, now), Verdict::Allow);
        // bo's own bucket holds 30, the tenant's 20: refused, and neither is touched.
        assert_eq!(
            spend("bo", 25, now),
            Verdict::Deny {
                retry_after_secs: 1
            }
        );
        assert_eq!(spend("bo", 20, now), Verdict::Allow);
        assert!(matches!(spend("ana", 1, now), Verdict::Deny { .. }));
        // Two seconds on, bo's own bucket holds 12 (1/s) and the tenant's 20 (10/s): 15 waits
        // the 3s bo's own needs, the longer of the two.
        let later = now + Duration::from_secs(2);
        match spend("bo", 15, later) {
            Verdict::Deny { retry_after_secs } => assert_eq!(retry_after_secs, 3),
            verdict => panic!("{verdict:?}"),
        }
        // A refund returns to both.
        refund("bo", 10, later);
        assert_eq!(spend("bo", 10, later), Verdict::Allow);
    }

    /// R12: a reload that changes a rate keeps the bucket: what a caller spent stays spent, and
    /// a raised rate refills it faster from there rather than handing it a full one.
    #[test]
    fn a_changed_rate_keeps_the_bucket() {
        let (limiter, table) = rated_limiter(McpLimitsConfig::default());
        let tenant = |rate: u32| CallerRates {
            key: MeterRates::default(),
            tenant: Some(("acme".to_string(), writes(rate, rate))),
        };
        table.lock().unwrap().insert("ana".into(), tenant(60));
        assert_eq!(limiter.check_write(&key("ana"), 60), Verdict::Allow);
        table.lock().unwrap().insert("ana".into(), tenant(6_000));
        assert!(
            matches!(limiter.check_write(&key("ana"), 60), Verdict::Deny { .. }),
            "a raised rate must not refill the bucket at once"
        );
        // A lowered one caps what the bucket holds.
        table.lock().unwrap().insert("ana".into(), tenant(6));
        assert!(matches!(
            limiter.check_write(&key("ana"), 7),
            Verdict::Deny { .. }
        ));
    }

    /// R12: a stanza's limits name a burst with its rate, and a rate within a ceiling is neither
    /// unmetered nor faster nor larger at once; a ceiling metering nothing holds anything.
    #[test]
    fn limits_are_read_and_held_within_a_ceiling() {
        let limits = RateLimits {
            write_documents_per_minute: Some(600),
            write_burst: Some(1_200),
            ..Default::default()
        };
        assert_eq!(limits.rates().unwrap(), writes(600, 1_200));
        assert!(RateLimits::default().rates().unwrap().is_empty());
        let burst_alone = RateLimits {
            tool_call_burst: Some(5),
            ..Default::default()
        };
        let err = burst_alone.rates().unwrap_err();
        assert!(
            err.contains("tool_call_burst without tool_calls_per_minute"),
            "{err}"
        );

        let rate = |per_minute, burst| Rate { per_minute, burst };
        assert!(rate(60, 0).within(rate(600, 0)));
        assert!(!rate(601, 0).within(rate(600, 0)));
        assert!(
            !rate(60, 700).within(rate(600, 0)),
            "a burst past the ceiling's capacity"
        );
        assert!(
            !rate(0, 0).within(rate(600, 0)),
            "unmetered is past any ceiling"
        );
        assert!(rate(0, 0).within(rate(0, 0)));
        let past = writes(700, 0).first_past(&writes(600, 0)).unwrap();
        assert_eq!(past, "writes 700/min is past 600/min");
        assert_eq!(writes(700, 0).first_past(&MeterRates::default()), None);
        assert_eq!(RateLimits::from(writes(600, 0)).write_burst, None);
    }
}
