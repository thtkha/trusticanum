#!/bin/bash
set -euo pipefail
umask 077

# Never listen on all host interfaces. The bridge variant has a different
# network namespace and publishes its guest port only to host loopback.
case ${TRUSTICANUM_NETWORK:-loopback} in
    bridge) port=8443; address=0.0.0.0 ;;
    loopback) port=${TRUSTICANUM_PORT:-18443}; address=127.0.0.1 ;;
    *) echo "Invalid Trusticanum network mode" >&2; exit 2 ;;
esac
[[ $port =~ ^[1-9][0-9]{3,4}$ && $port -gt 1023 && $port -le 65535 ]] || exit 2

cd /var/lib/trusticanum
case ${1:-} in
    health)
        exec openssl s_client -connect "127.0.0.1:$port" -verify_ip 127.0.0.1 \
            -verify_return_error -CAfile state/ca.pem -brief </dev/null >/dev/null 2>&1 ;;
    start) ;;
    *) exec trusticanum "$@" ;;
esac

name=${TRUSTICANUM_WORKSPACE:-Trusticanum}
if [[ ! -e state ]]; then
    # Stage the whole identity together. A partial database or missing TLS
    # file in existing state must never silently become a new workspace.
    stage=$(mktemp -d .first-start.XXXXXXXX)
    signing=$(mktemp -d /tmp/signing.XXXXXXXX)
    trap 'rm -rf -- "$stage" "$signing"' EXIT
    trusticanum server --dir "$PWD/$stage/workspace" init --workspace "$name" >/dev/null
    printf '%s\n' "$name" >"$stage/name"
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -noenc -days 3650 \
        -subj '/CN=Trusticanum local CA' -addext 'basicConstraints=critical,CA:TRUE,pathlen:0' \
        -addext 'keyUsage=critical,keyCertSign,cRLSign' -addext 'subjectKeyIdentifier=hash' -keyout "$signing/ca.key" -out "$stage/ca.pem"
    openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -noenc \
        -subj '/CN=Trusticanum headless' -keyout "$stage/server.key" -out "$signing/server.csr"
    printf '%s\n' 'subjectAltName=IP:127.0.0.1' 'extendedKeyUsage=serverAuth' \
        'keyUsage=critical,digitalSignature' 'basicConstraints=critical,CA:FALSE' \
        'subjectKeyIdentifier=hash' 'authorityKeyIdentifier=keyid:always' >"$signing/extensions"
    openssl x509 -req -in "$signing/server.csr" -CA "$stage/ca.pem" -CAkey "$signing/ca.key" \
        -CAserial "$signing/serial" -CAcreateserial -days 825 -extfile "$signing/extensions" -out "$stage/server.pem"
    # Only the public CA and the server's own keypair persist.
    rm -rf -- "$signing"
    mv -Tn -- "$stage" state
    [[ ! -d $stage ]] || { echo "Concurrent workspace initialization" >&2; exit 1; }
    trap - EXIT
fi
[[ -d state && ! -L state && -f state/name && $(<state/name) == "$name" ]] ||
    { echo "Existing volume is incomplete or bound to another workspace" >&2; exit 1; }
openssl verify -verify_ip 127.0.0.1 -CAfile state/ca.pem state/server.pem >/dev/null
args=(server serve --listen "$address:$port" --cert state/server.pem --key state/server.key)
if [[ -n ${TRUSTICANUM_WEB_ORIGIN:-} ]]; then
    args+=(--web-root /usr/share/trusticanum/web --web-origin "$TRUSTICANUM_WEB_ORIGIN")
fi
exec trusticanum "${args[@]}"
