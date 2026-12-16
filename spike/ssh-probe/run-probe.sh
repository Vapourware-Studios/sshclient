#!/usr/bin/env bash
# Runs the russh probe and the ssh2 baseline against throwaway OpenSSH servers.
#
# Everything lives in a fresh temp dir: host keys, client keys, an ssh-agent,
# and sshd instances bound to 127.0.0.1 that accept only those client keys.
# All of it is killed and deleted on exit. Needs: sshd, ssh-keygen, ssh-agent,
# node, cargo. Run from anywhere: ./spike/ssh-probe/run-probe.sh
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
SSHD="$(command -v sshd || echo /usr/sbin/sshd)"
SFTP_SERVER=""
for candidate in /usr/libexec/sftp-server /usr/lib/openssh/sftp-server /usr/libexec/openssh/sftp-server; do
  if [ -x "$candidate" ]; then SFTP_SERVER="$candidate"; break; fi
done
USER_NAME="$(id -un)"
BASE_PORT="${PROBE_PORT:-22220}"
ECHO_PORT=$((BASE_PORT + 9))
BENCH_MB="${PROBE_BENCH_MB:-64}"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/sshprobe.XXXXXX")"
PIDS=()
cleanup() {
  for pid in "${PIDS[@]:-}"; do [ -n "$pid" ] && kill "$pid" 2>/dev/null || true; done
  [ -n "${SSH_AGENT_PID:-}" ] && kill "$SSH_AGENT_PID" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT

mkdir -p "$WORK/hostkeys" "$WORK/keys"
log() { printf '\n== %s\n' "$*"; }

log "build"
(cd "$HERE" && cargo build --release -q)
PROBE="$HERE/target/release/ssh-probe"
BASELINE=(node "$HERE/ssh2-baseline.cjs")

# ---- client keys: every format a user might paste, plus what the app generates
k() { ssh-keygen -q -C probe "$@" ; }
k -t ed25519            -N ''          -f "$WORK/keys/ed25519_openssh"
k -t ed25519            -N probe-pass  -f "$WORK/keys/ed25519_openssh_enc"
k -t rsa -b 3072        -N ''          -f "$WORK/keys/rsa_openssh"
k -t rsa -b 3072        -N probe-pass  -f "$WORK/keys/rsa_openssh_enc"
k -t rsa -b 2048 -m PEM -N ''          -f "$WORK/keys/rsa_pem_pkcs1"
k -t rsa -b 2048 -m PEM -N probe-pass  -f "$WORK/keys/rsa_pem_pkcs1_enc"
k -t rsa -b 2048 -m PKCS8 -N ''        -f "$WORK/keys/rsa_pkcs8"
k -t rsa -b 2048 -m PKCS8 -N probe-pass -f "$WORK/keys/rsa_pkcs8_enc"
for b in 256 384 521; do k -t ecdsa -b $b -N '' -f "$WORK/keys/ecdsa${b}_openssh"; done
k -t ecdsa -b 256 -m PEM   -N ''       -f "$WORK/keys/ecdsa256_pem_sec1"
k -t ecdsa -b 256 -m PKCS8 -N ''       -f "$WORK/keys/ecdsa256_pkcs8"
"${BASELINE[@]}" gen "$WORK/keys"
cat "$WORK"/keys/*.pub > "$WORK/authorized_keys"
chmod 600 "$WORK/authorized_keys"

# ---- servers: one per ECDSA curve (sshd keeps one host key per type)
for t in ed25519 rsa; do ssh-keygen -q -t $t -N '' -f "$WORK/hostkeys/$t"; done
for b in 256 384 521; do ssh-keygen -q -t ecdsa -b $b -N '' -f "$WORK/hostkeys/ecdsa$b"; done

start_sshd() { # port, hostkey files...
  local port=$1; shift
  local cfg="$WORK/sshd_$port.conf"
  {
    echo "Port $port"
    echo "ListenAddress 127.0.0.1"
    for hk in "$@"; do echo "HostKey $hk"; done
    echo "PidFile $WORK/sshd_$port.pid"
    echo "AuthorizedKeysFile $WORK/authorized_keys"
    echo "StrictModes no"
    # Probe runs many short connections, some meant to fail; OpenSSH 9.8+
    # would otherwise start refusing loopback.
    echo "PerSourcePenalties no"
    echo "UsePAM no"
    echo "PasswordAuthentication no"
    echo "KbdInteractiveAuthentication no"
    echo "AllowTcpForwarding yes"
    echo "AllowAgentForwarding yes"
    echo "Compression yes"
    # OpenSSH 10 turned finite-field DH off by default; ssh2 still offers it,
    # and older servers may still only speak it, so switch it back on to test.
    echo "KexAlgorithms +diffie-hellman-group-exchange-sha256,diffie-hellman-group14-sha256,diffie-hellman-group16-sha512,diffie-hellman-group18-sha512"
    echo "HostKeyAlgorithms +ssh-rsa"
    echo "PubkeyAcceptedAlgorithms +ssh-rsa"
    echo "Subsystem sftp $SFTP_SERVER"
  } > "$cfg"
  "$SSHD" -f "$cfg" -D -e 2>>"$WORK/sshd_$port.log" &
  PIDS+=($!)
}
start_sshd "$BASE_PORT"       "$WORK/hostkeys/ed25519" "$WORK/hostkeys/rsa" "$WORK/hostkeys/ecdsa256"
start_sshd $((BASE_PORT + 1)) "$WORK/hostkeys/ecdsa384"
start_sshd $((BASE_PORT + 2)) "$WORK/hostkeys/ecdsa521"

node -e "require('net').createServer(s => s.pipe(s)).listen($ECHO_PORT, '127.0.0.1')" &
PIDS+=($!)

eval "$(ssh-agent -s -a "$WORK/agent.sock")" > /dev/null
ssh-add -q "$WORK/keys/ed25519_openssh" 2>/dev/null
sleep 1

KEY="$WORK/keys/ed25519_openssh"

log "algorithm coverage (ssh2 defaults vs russh)"
"$PROBE" algos

log "key parsing — russh"
"$PROBE" keys "$WORK/keys" | tee "$WORK/keys.russh"
log "key parsing — ssh2 (today)"
"${BASELINE[@]}" fp "$WORK/keys" | tee "$WORK/keys.ssh2"
log "fingerprint diff (empty = identical)"
diff "$WORK/keys.ssh2" "$WORK/keys.russh" || true

log "host key string the vault stores — ssh2 vs russh"
"${BASELINE[@]}" hostkey "$BASE_PORT" "$USER_NAME" "$KEY"
"$PROBE" connect "$BASE_PORT" "$USER_NAME" "$KEY" hostkey=ssh-ed25519

log "interop matrix: each algorithm pinned alone against OpenSSH $(ssh -V 2>&1 | cut -d, -f1)"
for a in curve25519-sha256@libssh.org curve25519-sha256 ecdh-sha2-nistp256 ecdh-sha2-nistp384 \
         ecdh-sha2-nistp521 diffie-hellman-group-exchange-sha256 diffie-hellman-group14-sha256 \
         diffie-hellman-group15-sha512 diffie-hellman-group16-sha512 diffie-hellman-group17-sha512 \
         diffie-hellman-group18-sha512; do
  "$PROBE" connect "$BASE_PORT" "$USER_NAME" "$KEY" "kex=$a"
done
for a in ssh-ed25519 rsa-sha2-512 rsa-sha2-256 ssh-rsa ecdsa-sha2-nistp256; do
  "$PROBE" connect "$BASE_PORT" "$USER_NAME" "$KEY" "hostkey=$a"
done
"$PROBE" connect $((BASE_PORT + 1)) "$USER_NAME" "$KEY" hostkey=ecdsa-sha2-nistp384
"$PROBE" connect $((BASE_PORT + 2)) "$USER_NAME" "$KEY" hostkey=ecdsa-sha2-nistp521
for a in aes128-gcm@openssh.com aes256-gcm@openssh.com aes128-ctr aes192-ctr aes256-ctr \
         chacha20-poly1305@openssh.com; do
  "$PROBE" connect "$BASE_PORT" "$USER_NAME" "$KEY" "cipher=$a"
done
for a in hmac-sha2-256-etm@openssh.com hmac-sha2-512-etm@openssh.com hmac-sha1-etm@openssh.com \
         hmac-sha2-256 hmac-sha2-512 hmac-sha1; do
  "$PROBE" connect "$BASE_PORT" "$USER_NAME" "$KEY" cipher=aes256-ctr "mac=$a"
done

log "client auth with every key that parsed"
for f in "$WORK"/keys/*; do
  case "$f" in *.pub) continue ;; esac
  printf '%-24s ' "$(basename "$f")"
  { "$PROBE" connect "$BASE_PORT" "$USER_NAME" "$f" 2>&1 || true; } | sed 's/hostkey-sha256-hex=.*//'
done

log "features ssh.js uses"
"$PROBE" full "$BASE_PORT" "$USER_NAME" "$KEY" "$ECHO_PORT"

log "SFTP throughput (${BENCH_MB}MB over loopback)"
"$PROBE" bench "$BASE_PORT" "$USER_NAME" "$KEY" "$BENCH_MB"
"${BASELINE[@]}" bench "$BASE_PORT" "$USER_NAME" "$KEY" "$BENCH_MB"
