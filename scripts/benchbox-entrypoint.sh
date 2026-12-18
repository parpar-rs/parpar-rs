#!/bin/sh
# benchbox entrypoint: join the tailnet, start sshd (optional), sync the
# repo, build once, then keep tailscaled running in the foreground.
#
# env:
#   TS_AUTHKEY      tailscale auth key (reusable+ephemeral+tagged). If unset
#                   and the state volume is empty, `tailscale up` runs in the
#                   background and prints a login URL to `docker logs` - that
#                   lands the node on the *volunteer's* tailnet, which is
#                   probably not what you want.
#   TS_HOSTNAME     node name on the tailnet (default: parpar-benchbox)
#   AUTHORIZED_KEYS public keys for plain `ssh -p 2222 root@<node>` - use
#                   this when the tailnet has no ssh ACL for tailscale ssh
#   GIT_REPO        repo to clone (default: github parpar-rs/parpar-rs)
#   GIT_REF         ref checked out at boot (default: master)
#   AUTO_BUILD      0 to skip the initial `cargo build --release -p parpar`
set -u

log() { echo "[benchbox] $*"; }

TS_HOST=${TS_HOSTNAME:-parpar-benchbox}
GIT_REPO=${GIT_REPO:-https://github.com/parpar-rs/parpar-rs.git}
GIT_REF=${GIT_REF:-master}

mkdir -p /var/lib/tailscale /run/sshd /root/.ssh
echo "TS_HOSTNAME=$TS_HOST" > /etc/benchbox-env

# --- tailscaled: kernel tun when available, userspace netstack otherwise ---
if [ -c /dev/net/tun ]; then
    tailscaled --statedir=/var/lib/tailscale &
    TS_MODE=kernel
else
    log "no /dev/net/tun - userspace networking"
    log "(plain sshd is unreachable; tailscale ssh still works,"
    log " AUTHORIZED_KEYS ssh is forwarded to tailnet port 2222)"
    tailscaled --statedir=/var/lib/tailscale --tun=userspace-networking &
    TS_MODE=userspace
fi
TSD=$!

for _ in $(seq 1 100); do
    tailscale status >/dev/null 2>&1 && break
    kill -0 $TSD 2>/dev/null || { log "FATAL: tailscaled exited"; exit 1; }
    sleep 0.2
done

if [ -n "${TS_AUTHKEY:-}" ]; then
    tailscale up --authkey="$TS_AUTHKEY" --hostname="$TS_HOST" --ssh \
        || log "WARN: tailscale up failed"
else
    log "no TS_AUTHKEY - watch logs for a login URL"
    tailscale up --hostname="$TS_HOST" --ssh &
fi

# --- sshd on 2222 (tailscaled's own ssh owns :22 on the tailnet ip) ---
KEYS=/root/.ssh/authorized_keys
[ -f /benchbox-secrets/authorized_keys ] && \
    cat /benchbox-secrets/authorized_keys >> $KEYS
[ -n "${AUTHORIZED_KEYS:-}" ] && echo "$AUTHORIZED_KEYS" >> $KEYS
if [ -s $KEYS ]; then
    ssh-keygen -A
    printf 'Port 2222\n' > /etc/ssh/sshd_config.d/benchbox.conf
    /usr/sbin/sshd
    if [ "$TS_MODE" = userspace ]; then
        tailscale serve --bg --tcp=2222 tcp://localhost:2222 >/dev/null 2>&1 \
            || log "WARN: tailscale serve for sshd failed"
    fi
    log "sshd on :2222 for AUTHORIZED_KEYS access"
fi

# --- repo sync (volume-persistent across restarts and image updates) ---
if [ -d /src/.git ]; then
    git -C /src remote set-url origin "$GIT_REPO"
    git -C /src fetch origin --prune
else
    git clone "$GIT_REPO" /src
fi
if [ -n "$GIT_REF" ]; then
    git -C /src fetch origin "$GIT_REF" \
        && git -C /src checkout --detach FETCH_HEAD \
        || log "WARN: cannot checkout GIT_REF=$GIT_REF"
fi
log "repo at $(git -C /src rev-parse --short HEAD 2>/dev/null || echo '?')"

# --- initial build so the box is ready when you ssh in ---
if [ "${AUTO_BUILD:-1}" != "0" ]; then
    log "cargo build --release -p parpar ..."
    (cd /src && cargo build --release -p parpar) \
        && log "build ok" \
        || log "WARN: build failed - ssh in and run bench-sync yourself"
fi

cat >/etc/motd <<EOF
parpar-rs bench box
  bench-sync <branch|tag|sha>   fetch ref + cargo build --release
  bench-sync                    rebuild current checkout
  bench [--small] [bench.py]    run the benchmark suite vs ParPar + turbo
EOF

log "ready - tailscale ssh root@$TS_HOST  or  ssh -p 2222 root@$TS_HOST"
log "inside: bench-sync <branch> && bench --small"
wait $TSD
