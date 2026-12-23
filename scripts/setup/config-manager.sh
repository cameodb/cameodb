#!/bin/bash

# CameoDB Configuration Manager
# Tool for generating, validating, and managing CameoDB configurations

set -e

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

echo "🔧 CameoDB Configuration Manager"
echo

# Function to show help
show_help() {
    cat << EOF
Usage: $0 <command> [options]

Commands:
  generate [FILE] [PROFILE]
                      Generate a full configuration (default: cameodb.toml, local) for a
                      profile: local (this machine only), internal (a trusted network) or
                      external (an untrusted one)
  validate [FILE]     Check a configuration as the node would, without starting it
  env-template        Generate environment variable template
  multi-disk          Generate multi-disk configuration template
  performance         Generate high-performance configuration template
  minimal             Generate minimal configuration template

Options:
  -h, --help         Show this help message

Examples:
  $0 generate                          # Generate default config
  $0 generate config/production.toml external   # For an untrusted network
  $0 validate cameodb.toml            # Validate existing config
  $0 env-template                     # Show environment variables
  $0 multi-disk                       # Multi-disk configuration
  $0 performance                      # High-performance setup
EOF
}

# The node's own binary, built if it is not there yet.
cameodb() {
    if [[ ! -f "$PROJECT_ROOT/target/release/cameodb" ]]; then
        echo "Building CameoDB binary..." >&2
        (cd "$PROJECT_ROOT" && cargo build --release --bin cameodb) >&2
    fi
    "$PROJECT_ROOT/target/release/cameodb" "$@"
}

# Function to generate sample configuration
generate_config() {
    local output_file="${1:-cameodb.toml}"
    local profile="${2:-local}"
    local content

    echo "📝 Generating configuration for the '$profile' profile: $output_file"

    # Held until it is whole, so a refused profile leaves the file as it was.
    content="$(cameodb generate-config --profile "$profile")"
    printf '%s\n' "$content" > "$output_file"

    echo "✅ Configuration generated: $output_file"
    if [[ "$profile" != "local" ]]; then
        echo "   The files it needs before the node starts are listed at its top"
    fi
    echo "   Check it with: $0 validate $output_file"
}

# Function to validate configuration
validate_config() {
    local config_file="${1:-cameodb.toml}"

    if [[ ! -f "$config_file" ]]; then
        echo "❌ Configuration file not found: $config_file"
        exit 1
    fi

    echo "🔍 Validating configuration: $config_file"

    if ! cameodb check-config -c "$config_file"; then
        echo "❌ The configuration did not pass"
        exit 1
    fi
    echo "✅ Configuration is valid"
}

# Function to generate environment variable template
generate_env_template() {
    echo "📄 Environment Variable Template"
    echo "Add these to your .env file or export them:"
    echo
    
    cat << EOF
# HTTP Server Configuration
export CAMEODB_HTTP_PORT=9480
export CAMEODB_HTTP_BIND_ADDRESS="127.0.0.1"

# Node Configuration
export CAMEODB_NODE_LABEL="cameo-node-01"
export CAMEODB_NODE_ZONE="default"
# Who can reach the node: local, internal or external. An address other than loopback above
# needs internal or external.
export CAMEODB_PROFILE="local"

# Authentication: the digest \`cameodb keygen --role admin\` prints
# export CAMEODB_SECURITY_ENABLED=true
# export CAMEODB_API_KEY_HASH="sha256:..."
# export CAMEODB_API_KEY_ROLE=admin

# Cluster Configuration. The pre-shared key is one 32-byte hex key, the same on every node
# (openssl rand -hex 32), and required unless the profile is local.
# export CAMEODB_CLUSTER_ENABLED=true
# export CAMEODB_CLUSTER_PORT=9580
# export CAMEODB_SEED_NODES="10.0.1.5:9580,10.0.1.6:9580"
# export CAMEODB_CLUSTER_PSK_FILE="/etc/cameodb/cluster.psk"

# Storage Configuration (colon-separated paths for multi-disk)
export CAMEODB_DATA_PATHS="./data/cameodb:/mnt/disk1/cameodb:/mnt/disk2/cameodb"

# Search Configuration
export CAMEODB_INDEXER_MEMORY_MIN_MB=16
export CAMEODB_INDEXER_MEMORY_MAX_MB=256
export CAMEODB_TOTAL_MEMORY_LIMIT_MB=1024
export CAMEODB_MEMORY_PRESSURE_THRESHOLD_PERCENT=80
export CAMEODB_DEFAULT_SEARCH_LIMIT=10

# How long the descriptions of an index and of a field may be, in characters: what an agent
# chooses them by
export CAMEODB_MAX_INDEX_DESCRIPTION_CHARS=512
export CAMEODB_MAX_FIELD_DESCRIPTION_CHARS=200

# Example usage:
# source .env && cargo run --release --bin cameodb
EOF
}

# Function to generate multi-disk configuration
generate_multi_disk_config() {
    local output_file="${1:-cameodb-multi-disk.toml}"
    
    echo "💾 Generating multi-disk configuration: $output_file"
    
    cat > "$output_file" << 'EOF'
# CameoDB Multi-Disk Configuration
# Optimized for systems with multiple storage devices

[node]
label = "cameodb-multi-disk"
# This machine only. For a node other hosts reach, set "internal" or "external" with the bind
# address below: `cameodb generate-config --profile internal` shows what each needs.
profile = "local"

[network.http]
port = 9480
bind_address = "127.0.0.1"
request_timeout_secs = 60  # Longer timeout for large operations
cors_allowed_origins = []

[storage]
# Multiple mount points for distributed data
data_paths = [
  "/mnt/nvme1/cameodb",
  "/mnt/nvme2/cameodb",
  "/mnt/ssd1/cameodb",
  "/mnt/ssd2/cameodb"
]
disk_usage_threshold_percent = 85  # Conservative threshold
wal_sync = true
wal_segment_size_mb = 128    # Larger WAL segments
max_shards_per_node = 50     # More shards for multi-disk setup

[limits]
max_body_size_mb = 50  # Larger request size
total_memory_limit_mb = 4096  # 4GB total limit

[search]
indexer_memory_min_mb = 32
indexer_memory_max_mb = 512   # More memory per shard
memory_pressure_threshold_percent = 75
search_threads = 16          # More threads for parallel search
default_search_limit = 20
EOF
    
    echo "✅ Multi-disk configuration generated: $output_file"
    echo "   Customize the data_paths for your specific mount points"
}

# Function to generate performance configuration
generate_performance_config() {
    local output_file="${1:-cameodb-performance.toml}"
    
    echo "🚀 Generating high-performance configuration: $output_file"
    
    cat > "$output_file" << 'EOF'
# CameoDB High-Performance Configuration
# Optimized for maximum throughput and low latency

[node]
label = "cameodb-high-perf"
# This machine only. For a node other hosts reach, set "internal" or "external" with the bind
# address below: `cameodb generate-config --profile internal` shows what each needs.
profile = "local"

[network.http]
port = 9480
bind_address = "127.0.0.1"
request_timeout_secs = 15    # Aggressive timeout
cors_allowed_origins = []    # Disable CORS for performance

[storage]
data_paths = ["./data/cameodb"]
disk_usage_threshold_percent = 95  # Use more disk space
wal_sync = false             # No fsync. Reloadable data only: a crash loses the writes
                             # since the last index commit.
wal_segment_size_mb = 256    # Large WAL segments
max_shards_per_node = 100    # Many shards for parallelism

[limits]
max_body_size_mb = 100  # Large request size
total_memory_limit_mb = 8192  # 8GB total limit

[search]
indexer_memory_min_mb = 64    # Higher baseline memory
indexer_memory_max_mb = 1024  # Maximum memory allocation
memory_pressure_threshold_percent = 90  # High memory usage
search_threads = 32          # Maximum parallelism
default_search_limit = 50
EOF
    
    echo "✅ High-performance configuration generated: $output_file"
    echo "   ⚠️  Note: This config prioritizes speed over durability"
}

# Function to generate minimal configuration
generate_minimal_config() {
    local output_file="${1:-cameodb-minimal.toml}"
    
    echo "🔍 Generating minimal configuration: $output_file"
    
    cat > "$output_file" << 'EOF'
# CameoDB Minimal Configuration
# Lightweight setup for development and testing

[node]
label = "cameodb-minimal"
# This machine only. For a node other hosts reach, set "internal" or "external" with the bind
# address below: `cameodb generate-config --profile internal` shows what each needs.
profile = "local"

[network.http]
port = 9480
bind_address = "127.0.0.1"

[storage]
data_paths = ["./data/cameodb"]
max_shards_per_node = 5

[limits]
total_memory_limit_mb = 256

[search]
indexer_memory_min_mb = 16
indexer_memory_max_mb = 64
search_threads = 2
default_search_limit = 5
EOF
    
    echo "✅ Minimal configuration generated: $output_file"
    echo "   Perfect for development and resource-constrained environments"
}

# Main command processing
case "${1:-help}" in
    generate)
        generate_config "$2" "$3"
        ;;
    validate)
        validate_config "$2"
        ;;
    env-template)
        generate_env_template
        ;;
    multi-disk)
        generate_multi_disk_config "$2"
        ;;
    performance)
        generate_performance_config "$2"
        ;;
    minimal)
        generate_minimal_config "$2"
        ;;
    help|--help|-h)
        show_help
        ;;
    *)
        echo "❌ Unknown command: $1"
        echo
        show_help
        exit 1
        ;;
esac
