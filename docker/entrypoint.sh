#!/bin/sh
# Folders mounted from the host often belong to root; give them to the quark user, then drop
# root before starting. `quark ctl` (docker exec) runs as root and can still reach the socket.
#
# Updates installed from the dashboard live on the data volume (QUARK_INSTALL=volume). One runs
# instead of the image's binary only if it was installed over this same image, is not older and
# passes its check (`quark select-binary`, run as the quark user); otherwise the image's binary
# runs and the log says why. Deploying another image always decides the version.
set -eu
bin=${QUARK_IMAGE_BINARY:-/usr/local/bin/quark}
dir=${QUARK_UPDATE_DIR:-/var/lib/quark/bin}

pick() {
    if [ "${QUARK_INSTALL:-}" != volume ] || [ ! -e "$dir/quark" ]; then
        return 0
    fi
    chosen=$("$@" "$bin" select-binary "$dir") || chosen=""
    if [ "$chosen" = "$dir/quark" ]; then
        bin=$chosen
    fi
}

if [ "$(id -u)" = "0" ] && [ "${1:-run}" = "run" ]; then
    mkdir -p /etc/quark/certs /var/lib/quark
    # Only what isn't quark's yet: a recursive chown rewrites every file, uploads included,
    # on every start.
    find /etc/quark /var/lib/quark \( ! -user quark -o ! -group quark \) -exec chown -h quark:quark {} +
    pick setpriv --reuid=quark --regid=quark --init-groups --inh-caps=-all
    exec setpriv --reuid=quark --regid=quark --init-groups --inh-caps=-all "$bin" "$@"
fi
if [ "${1:-run}" = "run" ]; then
    pick
fi
exec "$bin" "$@"
