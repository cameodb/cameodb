# Cluster

The `cluster` crate holds two things: who a node is (`NodeIdentity`), and which member of a ring a key
belongs to (`ConsistentRing`). It has no network, no storage and no state of its own; only the
[`server`](../server/README.md) crate uses it.

**In the server the members of the ring are shards, not nodes.** Each shard is put on the ring as a
`NodeIdentity` with 256 tokens, and `get_owner(key)` answers a shard's id. Which node holds that shard is
said by the coordinator's shard map. So a key belongs to a shard for good, wherever the shard is.

## Node identity

### UUID (Universally Unique Identifier)
- A node's is derived from its libp2p peer id (UUID v5), so it follows from the node's key, and a
  connection proves it
- The key is saved in `node_identity.json`, readable by its owner only. A node that cannot read that file
  refuses to start, since a new key would make it another node
- A shard's is random (UUID v4, `NodeIdentity::new()`)
- Example: `550e8400-e29b-41d4-a716-446655440000`

### Name
- 3 characters, Base36 (0-9, A-Z), from the first 2 bytes of the UUID, padded with zeros: `A1B`, `X9Z`, `007`
- For logs and listings. Two nodes may have the same one; the UUID is what identifies a node

**Note:** The server configuration also supports an optional `node.label` parameter for more descriptive node naming (e.g., `cameodb-node-1`), which is separate from the cluster crate's `NodeIdentity.name` field.

**Algorithm:**
```rust
fn humanize_uuid(uuid: &Uuid) -> String {
    let bytes = uuid.as_bytes();
    let prefix = u16::from_be_bytes([bytes[0], bytes[1]]) as u32;
    let encoded = to_base36(prefix);
    // Zero-pad to 3 characters
    format!("{:0>3}", encoded)
}
```

## Virtual Node (VNode) Strategy

Each member of the ring holds **256 tokens**, points on a circle of 64-bit numbers, and owns the keys that
fall just before each of them. More tokens spread the keys more evenly and cost more memory: 256 are 2 KB
as a list, and about 6 KB on the ring, for each member.

### Token Generation Algorithm

Each virtual node token is generated deterministically using XXH3:

```rust
fn generate_tokens(uuid: Uuid) -> Vec<u64> {
    (0..256).map(|index| {
        let mut hasher = xxh3::Xxh3::new();
        hasher.update(uuid.as_bytes());      // The member
        hasher.update(&index.to_be_bytes()); // Which of its tokens
        hasher.digest()
    }).collect()
}
```

The same UUID always gives the same tokens, so every node builds the same ring from the same members.

## Consistent Hashing Flow

How a key finds its member:

```mermaid
flowchart TD
    key["Key: user:123"] --> hash["XXH3 hash"]
    hash --> value["Hash value 0x1A2B3C4D"]
    value --> lookup["Ring lookup"]
    lookup --> decision{Token ≥ hash?}
    decision -->|yes| owner["Return the member's UUID"]
    decision -->|no| wrap["Wrap around"]
    wrap --> owner

    subgraph Ring["Consistent hash ring"]
        token1["Token 42 → member A1B"]
        token2["Token 108 → member X9Z"]
        token3["Token 200 → member A1B"]
        token4["Token 255 → member X9Z"]
    end

    lookup --> token1
    lookup --> token2
    lookup --> token3
    lookup --> token4
```

### Routing Algorithm

1. **Hash the Key**: `XXH3(key) → u64`
2. **Ring Lookup**: Find first token ≥ hash value using `BTreeMap::range(hash..)`
3. **Wrap-Around**: If no token found, use first token in ring
4. **Return Owner**: Return UUID associated with the token

```rust
pub fn get_owner(&self, key: &str) -> Option<Uuid> {
    if self.ring.is_empty() {
        return None;
    }

    let hash = hash_key(key.as_bytes());
    
    self.ring
        .range(hash..)           // Find tokens >= hash
        .map(|(_, uuid)| *uuid)
        .next()                  // First match
        .or_else(|| self.ring.values().copied().next()) // Wrap around
}
```

A lookup is a search in a `BTreeMap`, O(log n) in the number of tokens. When a member is added to n equal
ones, about 1 key in n + 1 moves, all of them to it; when one is removed, only its own keys move.

## Usage Examples

### Basic Usage

```rust
use cluster::{NodeIdentity, ConsistentRing};
use std::path::PathBuf;

// A node's identity is derived from its libp2p peer id, and saved beside its data
let identity = NodeIdentity::from_peer_id_bytes(b"peer id bytes");
identity.save(&PathBuf::from("./data/node_identity.json"))?;
println!("Node: {} ({})", identity.name, identity.uuid);

// Set up consistent hash ring
let mut ring = ConsistentRing::new();
ring.add_node(&identity);

// Which member a key belongs to
let owner = ring.get_owner("user:123");
println!("Key 'user:123' belongs to: {:?}", owner);
```

### Several members

```rust
use cluster::{NodeIdentity, ConsistentRing};

let mut ring = ConsistentRing::new();

// Each gets a random UUID, and a name from it
let node_a = NodeIdentity::new(); // e.g., "A1B" (from UUID bytes)
let node_b = NodeIdentity::new(); // e.g., "X9Z" (from UUID bytes)
let node_c = NodeIdentity::new(); // e.g., "M7K" (from UUID bytes)

ring.add_node(&node_a);
ring.add_node(&node_b);
ring.add_node(&node_c);

// Keys spread over the members
let keys = ["user:1", "user:2", "user:3", "order:100", "product:50"];
for key in &keys {
    let owner = ring.get_owner(key).unwrap();
    println!("{} → {}", key, owner);
}
```

### Adding and removing

```rust
use cluster::{NodeIdentity, ConsistentRing};

let mut ring = ConsistentRing::new();
let node_a = NodeIdentity::new();
let node_b = NodeIdentity::new();

ring.add_node(&node_a);
ring.add_node(&node_b);

let key = "important:data";
let initial_owner = ring.get_owner(key);

// A third member
let node_c = NodeIdentity::new();
ring.add_node(&node_c);

let new_owner = ring.get_owner(key);
// The same as before, or node_c: about 1 key in 3 moves to it

// Remove a member
ring.remove_node(&node_a.uuid);
let final_owner = ring.get_owner(key);
// Never node_a: its keys went to the members whose tokens come next
```

The server does not remove a lost node's shards from the ring. They stay its own, since their documents are
on it: a write to one is refused with `503` until the node is back, and a search says which node is
missing. How the server routes, merges and recovers is in
[crates/server/README.md](../server/README.md#4-routing-and-distribution), and a request's way through the
cluster in [docs/README.md](../../docs/README.md#how-a-request-crosses-the-cluster). Replicas, moving a
shard to another node and adding nodes to a cluster with data are planned in
[ROADMAP.md](../../ROADMAP.md), group V.

## Testing

```bash
cargo test -p cluster
```

`tests/ring_tests.rs` covers the ring: owners, wrap-around, removal, how evenly keys spread, and the same
members giving the same ring. `tests/identity_tests.rs` covers the identity: stable for a peer id, saved and
read back with its key, and the file's mode.
