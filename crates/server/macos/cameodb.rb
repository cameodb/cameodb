# The Homebrew formula, as a template: scripts/build/build-mac-package.sh fills in the @…@ and
# writes the result for the cameodb/homebrew-tap repository. Edit it here, not there.
class Cameodb < Formula
  desc "Search database that connects your data to AI"
  homepage "https://cameodb.com"
  url "@URL@"
  version "@VERSION@"
  sha256 "@SHA256@"
  license all_of: ["Apache-2.0", "MIT", "FSL-1.1-ALv2"]

  depends_on arch: :arm64
  depends_on :macos

  def install
    bin.install "cameodb"
    # The file names Homebrew's usual prefix; another one is possible.
    inreplace "cameodb.toml", "/opt/homebrew", HOMEBREW_PREFIX
    # Keeps a file that is there: the new default then goes beside it, as cameodb.toml.default.
    pkgetc.install "cameodb.toml"
    pkgshare.install "licenses"
  end

  # The data and the keys are for the user the service runs as alone.
  post_install_steps do
    mkdir_p "cameodb", base: :var
    mkdir_p "log/cameodb", base: :var
    mkdir_p "keys", base: :pkgetc
    mkdir_p "keys.d", base: :pkgetc
    set_permissions "cameodb", "0700", base: :var, recursive: false
    set_permissions ["keys", "keys.d"], "0700", base: :pkgetc, recursive: false
  end

  def caveats
    <<~EOS
      Studio, to browse and search:  http://localhost:9480/studio/
      Config:  #{pkgetc}/cameodb.toml
      Data:    #{var}/cameodb
      Logs:    #{var}/log/cameodb

      The node answers this machine only, without authentication.
      Uninstalling keeps the config, data and logs.
    EOS
  end

  service do
    run [opt_bin/"cameodb", "--config", etc/"cameodb/cameodb.toml"]
    # Started again after a failure, not after a stop.
    keep_alive successful_exit: false
    # The node ends by itself after 120 s if it cannot close its files. launchd was seen to take
    # this as 60 (macOS 27.3).
    stop_timeout 150
    error_log_path var/"log/cameodb/service.log"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/cameodb --version")

    port = free_port
    (testpath/"cameodb.toml").write <<~TOML
      [node]
      profile = "local"
      [network.http]
      bind_address = "127.0.0.1"
      port = #{port}
      [storage]
      data_paths = ["#{testpath}/data"]
    TOML
    pid = spawn bin/"cameodb", "--config", testpath/"cameodb.toml"
    begin
      health = shell_output("curl -s --retry 20 --retry-delay 1 --retry-connrefused " \
                            "http://127.0.0.1:#{port}/_cluster/health")
      assert_match '"status":"green"', health
    ensure
      Process.kill "TERM", pid
      Process.wait pid
    end
  end
end
