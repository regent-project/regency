#!/bin/sh
# regency all-in-one installer: turns this machine into a complete regency
# (RabbitMQ + CouchDB + every regency service and the web UI, one systemd
# unit). For trying regency, labs, small setups: one node, NOT highly
# available, security level 1 (authenticated; HTTPS with a generated
# certificate on the web UI and agent gateway, clear text on localhost).
#
#   curl -fsSL https://github.com/regent-project/regency/releases/latest/download/install.sh | sh
#
# Options (after `sh -s --`), or the environment variables in brackets:
#   --version <x.y.z>         regency release to install [REGENCY_VERSION]
#                             (default: the latest release)
#   --package <file>          install this regency-all-in-one .deb/.rpm
#                             instead of downloading one [REGENCY_PACKAGE]
#   --admin-password <pw>     initial password of the web UI's `admin`, first
#                             install only [REGENCY_ADMIN_PASSWORD]
#                             (default: generated and printed once)
#   --tls-names <n1,n2>       more names (DNS names, IP addresses) of the web
#                             UI's certificate, e.g. a DNS entry made for this
#                             machine [REGENCY_TLS_NAMES]; names given before
#                             are kept, a new one renews the certificate
#                             (same CA)
#   --tls-cert <file>         your own certificate for the web UI (PEM: the
#   --tls-key <file>          server certificate then its intermediates; the
#                             key unencrypted), copied to /etc/regency/tls/
#                             [REGENCY_TLS_CERT, REGENCY_TLS_KEY]
#   --no-start                install and configure, do not start regency
#   --reuse-data              when CouchDB still holds the data of an earlier
#   --delete-data             installation whose secrets are gone (e.g.
#                             /var/lib/regency removed): reuse it or delete
#                             it without asking (default: ask; reuse it when
#                             there is no terminal)
#   --uninstall               remove regency, keep its data: configuration,
#                             secrets, CouchDB/RabbitMQ data (running the
#                             script again brings everything back)
#   --uninstall --delete-data remove regency and everything it brought: its
#                             data, and RabbitMQ / CouchDB when this script
#                             installed them (asks for confirmation; --yes
#                             skips it)
#   -h, --help
#
# Supported: x86_64 with systemd; Debian 13+, Ubuntu 24.04+, RHEL 10 and
# compatibles (Rocky, Alma, CentOS Stream, Oracle), Fedora 40+ (best effort:
# CouchDB publishes no Fedora packages, its el10 ones are used).
#
# What it does (safe to run again; it also upgrades regency):
#   1. RabbitMQ 4.x from Team RabbitMQ's repositories, plugins management and
#      stream, listening on localhost only; an admin account `regency-admin`.
#   2. CouchDB 3.x from Apache's repositories, single node, on localhost
#      only, with an admin account.
#      A RabbitMQ or CouchDB already installed is reused, not reconfigured:
#      the script only enables the plugins it needs and adds its own admin
#      account (CouchDB: `regency-admin`, unless COUCHDB_ADMIN_USER and
#      COUCHDB_ADMIN_PASSWORD are given).
#   3. The regency-all-in-one package of the GitHub release; the admin
#      credentials go into /etc/regency/all-in-one.env (root:regency, 0640),
#      used only by `regencyctl init` at start.
#   4. Starts regency-all-in-one and waits until it is ready: web UI on
#      https://<machine>:8080 (port 8443: agent-gateway for regops agents),
#      both with a certificate of regency's built-in CA, generated at first
#      start (PLAIN_HTTP=true in /etc/regency/all-in-one.env for plain HTTP).
#      Hosts can be added at once (web UI: Hosts > Add host): the runner
#      generated its SSH key, the agent gateway its certificate and CA.

# Everything runs from main(), called on the last line: a truncated download
# runs nothing.
set -eu

REPO="regent-project/regency"
ENV_FILE="/etc/regency/all-in-one.env"
SECRETS_DIR="/var/lib/regency/secrets"
TLS_DIR="/var/lib/regency/tls"
OWN_TLS_DIR="/etc/regency/tls"
RABBITMQ_ADMIN="regency-admin"

# ---------------------------------------------------------------- utilities

if [ -t 1 ]; then
    BOLD="$(printf '\033[1m')"; RED="$(printf '\033[31m')"
    YELLOW="$(printf '\033[33m')"; RESET="$(printf '\033[0m')"
else
    BOLD=""; RED=""; YELLOW=""; RESET=""
fi

say() { printf '%s>>> %s%s\n' "$BOLD" "$*" "$RESET"; }
warn() { printf '%sWARNING: %s%s\n' "$YELLOW" "$*" "$RESET" >&2; }
die() { printf '%sERROR: %s%s\n' "$RED" "$*" "$RESET" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

usage() {
    cat <<'EOF'
regency all-in-one installer: RabbitMQ, CouchDB and every regency service on
this machine (single node, not highly available).

  curl -fsSL https://github.com/regent-project/regency/releases/latest/download/install.sh | sh
  curl -fsSL .../install.sh | sh -s -- [options]

Options (environment variable in brackets):
  --version <x.y.z>       regency release to install [REGENCY_VERSION] (default: latest)
  --package <file>        install this regency-all-in-one .deb/.rpm [REGENCY_PACKAGE]
  --admin-password <pw>   initial password of the web UI's `admin`, first install
                          only [REGENCY_ADMIN_PASSWORD] (default: generated, printed once)
  --tls-names <n1,n2>     more names of the web UI's certificate (DNS names, IP
                          addresses; comma separated) [REGENCY_TLS_NAMES]: names
                          given before are kept, a new one renews the certificate
                          (same CA, agents keep trusting it)
  --tls-cert <file>       your own certificate for the web UI, with --tls-key:
  --tls-key <file>        PEM chain (server certificate first) and unencrypted
                          PEM key, copied to /etc/regency/tls/web.{pem,key}
                          [REGENCY_TLS_CERT, REGENCY_TLS_KEY]
  --no-start              install and configure, do not start regency
  --reuse-data            data of an earlier installation found in CouchDB
  --delete-data           (its secrets gone): reuse or delete it without
                          asking (default: ask; reuse without a terminal)
  -h, --help

Existing RabbitMQ/CouchDB installations are reused; for CouchDB, pass an admin
account with COUCHDB_ADMIN_USER / COUCHDB_ADMIN_PASSWORD or one is added.

Uninstall:
  curl -fsSL .../install.sh | sh -s -- --uninstall
      remove regency, keep its configuration, secrets and data (RabbitMQ and
      CouchDB keep running): running the installer again brings it all back
  curl -fsSL .../install.sh | sh -s -- --uninstall --delete-data [--yes]
      remove regency and everything it brought, for good: its configuration,
      secrets and data, and RabbitMQ / CouchDB when the installer installed
      them (otherwise only regency's accounts, queues and databases in them)
EOF
}

# runs a command as root
as_root() {
    if [ -n "$SUDO" ]; then "$SUDO" "$@"; else "$@"; fi
}

# write_file <path> <mode> [owner:group] < content
write_file() {
    # a missing directory is created 0755 (e.g. /etc/rabbitmq before the
    # package: its service must read it); existing ones are left as they are
    as_root test -d "$(dirname "$1")" || as_root install -d -m 0755 "$(dirname "$1")"
    as_root sh -c 'umask 077; cat > "$1"' sh "$1"
    as_root chmod "$2" "$1"
    if [ -n "${3:-}" ]; then as_root chown "$3" "$1"; fi
}

# 32 alphanumerics: safe in env files, URLs and ini files
random_password() { LC_ALL=C tr -dc 'A-Za-z0-9' < /dev/urandom | head -c 32; }

# value of KEY in the env file ('' when absent or empty); never sourced
env_get() {
    as_root test -f "$ENV_FILE" || return 0
    as_root sed -n "s/^$1=//p" "$ENV_FILE" | tail -n 1 | sed "s/^'\(.*\)'\$/\1/; s/^\"\(.*\)\"\$/\1/"
}

# sets KEY='value' in the env file (replacing an active or commented line)
env_set() {
    as_root awk -v key="$1" -v val="$2" '
        BEGIN { line = key "=\x27" val "\x27"; done = 0 }
        $0 ~ "^#?" key "=" { if (!done) { print line; done = 1 }; next }
        { print }
        END { if (!done) print line }
    ' "$ENV_FILE" > "$TMP/env.new"
    as_root sh -c 'cat "$1" > "$2"' sh "$TMP/env.new" "$ENV_FILE"
    rm -f "$TMP/env.new"
}

# rabbitmqctl/rabbitmq-plugins as root, without Elixir's locale warning
rmq() { tool="$1"; shift; as_root env LC_ALL=C.UTF-8 ELIXIR_ERL_OPTIONS=+fnu "$tool" "$@"; }

# comments KEY out of the env file
env_unset() {
    as_root sed -i "s/^$1=.*/#$1=/" "$ENV_FILE"
}

# curl reading the credentials from stdin (never on the command line)
# usage: printf 'user = "u:p"\n' | curl_auth <url>
curl_auth() { curl -fs -o /dev/null --max-time 10 -K - "$1"; }

wait_for() { # <seconds> <command...>: until the command succeeds
    t="$1"; shift
    while ! "$@" >/dev/null 2>&1; do
        t=$((t - 2))
        [ "$t" -gt 0 ] || return 1
        sleep 2
    done
}

# a terminal to ask on, even when the script is piped into sh (stdin is then
# the script itself)
has_tty() { (exec < /dev/tty) 2>/dev/null; }

ask() { # <prompt>: the answer typed on the terminal
    printf '%s' "$1" > /dev/tty
    answer=""
    read -r answer < /dev/tty || true
    printf '%s' "$answer"
}

# ---------------------------------------------------------------- checks

detect_system() {
    [ "$(uname -s)" = Linux ] || die "regency's installer supports Linux only."
    case "$(uname -m)" in
        x86_64|amd64) ;;
        *) die "regency packages exist for x86_64 only (this machine: $(uname -m))." ;;
    esac
    [ -d /run/systemd/system ] || die "systemd is not running here (container?). \
Use the Docker quick start instead: https://github.com/$REPO/blob/main/deploy/compose/quickstart.yaml"
    [ -r /etc/os-release ] || die "cannot identify the distribution (/etc/os-release)."

    # Read os-release in a subshell: sourcing it here would overwrite the
    # script's own variables (it defines VERSION, NAME, ...).
    os_field() { # <name>: value of one os-release field, empty if absent
        # shellcheck disable=SC1091
        (. /etc/os-release; eval "printf '%s' \"\${$1:-}\"")
    }
    OS_ID="$(os_field ID)"; OS_LIKE="$(os_field ID_LIKE)"
    OS_VERSION_ID="$(os_field VERSION_ID)"; OS_VERSION="${OS_VERSION_ID:-0}"
    OS_MAJOR="${OS_VERSION%%.*}"
    OS_CODENAME="$(os_field VERSION_CODENAME)"
    OS_PRETTY_NAME="$(os_field PRETTY_NAME)"

    case " $OS_ID $OS_LIKE " in
        *" ubuntu "*)
            FAMILY=deb; DISTRO=ubuntu
            [ "$OS_ID" = ubuntu ] || OS_CODENAME="$(os_field UBUNTU_CODENAME)"; OS_CODENAME="${OS_CODENAME:-$(os_field VERSION_CODENAME)}"
            if [ "$OS_ID" = ubuntu ] && [ "$OS_MAJOR" -lt 24 ]; then
                die "Ubuntu 24.04 or newer is required (regency needs glibc 2.39)."
            fi ;;
        *" debian "*)
            FAMILY=deb; DISTRO=debian
            # testing/unstable have no VERSION_ID
            if [ "$OS_ID" = debian ] && [ -n "$OS_VERSION_ID" ] && [ "$OS_MAJOR" -lt 13 ]; then
                die "Debian 13 or newer is required (regency needs glibc 2.39)."
            fi ;;
        *" fedora "*)
            if [ "$OS_ID" = fedora ]; then
                FAMILY=rpm; DISTRO=fedora
                [ "$OS_MAJOR" -ge 40 ] || die "Fedora 40 or newer is required."
                warn "Fedora: CouchDB has no Fedora packages, its RHEL 10 ones are used (best effort)."
            else
                FAMILY=rpm; DISTRO=el
                [ "$OS_MAJOR" -ge 10 ] || die "RHEL 10 or a compatible release is required (glibc 2.39)."
            fi ;;
        *" rhel "*|*" centos "*)
            FAMILY=rpm; DISTRO=el
            [ "$OS_MAJOR" -ge 10 ] || die "RHEL 10 or a compatible release is required (glibc 2.39)." ;;
        *) die "unsupported distribution '$OS_ID' (supported: Debian, Ubuntu, RHEL-compatible, Fedora)." ;;
    esac
    [ "$FAMILY" = rpm ] || [ -n "$OS_CODENAME" ] || die "cannot find the distribution's codename."
}

setup_privileges() {
    SUDO=""
    if [ "$(id -u)" -ne 0 ]; then
        have sudo || die "run this script as root, or install sudo."
        SUDO=sudo
        say "Root privileges are needed: you may be asked for your password (sudo)."
        # Not `sudo -v`: it asks for a password unless *every* sudoers rule of
        # the user is NOPASSWD, so it prompts on cloud images (ubuntu user:
        # NOPASSWD:ALL plus the password rule of group sudo) and fails
        # without a terminal, while running a command would not need one.
        sudo true || die "sudo failed."
    fi
}

# ---------------------------------------------------------------- packages

pkg_installed() {
    if [ "$FAMILY" = deb ]; then
        dpkg-query -W -f='${Status}' "$1" 2>/dev/null | grep -q 'ok installed'
    else
        rpm -q "$1" >/dev/null 2>&1
    fi
}

apt_get() {
    as_root env DEBIAN_FRONTEND=noninteractive apt-get -q -y \
        -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold "$@"
}

install_prerequisites() {
    say "Installing prerequisites"
    if [ "$FAMILY" = deb ]; then
        apt_get update >/dev/null
        apt_get install curl gnupg ca-certificates apt-transport-https debconf-utils >/dev/null
    else
        as_root dnf -q -y install curl ca-certificates logrotate >/dev/null
    fi
}

# apt key from <url> to <keyring>
apt_key() {
    curl -fsSL "$1" | gpg --dearmor > "$TMP/key.gpg" || die "cannot download the signing key $1"
    write_file "$2" 0644 < "$TMP/key.gpg"
    rm -f "$TMP/key.gpg"
}

# ---------------------------------------------------------------- RabbitMQ

install_rabbitmq() {
    if pkg_installed rabbitmq-server; then
        RABBITMQ_FRESH=0
        say "RabbitMQ is already installed: reusing it (configuration left as is)"
    else
        RABBITMQ_FRESH=1
        say "Installing RabbitMQ (Team RabbitMQ repositories)"
        if [ "$FAMILY" = deb ]; then install_rabbitmq_deb; else install_rabbitmq_rpm; fi
        # localhost only; streams advertised as localhost (the services reach
        # them there); D3's partition handling (no-op on one node)
        write_file /etc/rabbitmq/conf.d/90-regency.conf 0644 <<'EOF'
# Written by regency's installer: everything on this host, localhost only.
# To let runners/hosts elsewhere connect, change the addresses below.
listeners.tcp.default = 127.0.0.1:5672
management.tcp.ip = 127.0.0.1
stream.listeners.tcp.1 = 127.0.0.1:5552
stream.advertised_host = localhost
cluster_partition_handling = pause_minority
EOF
    fi
    as_root systemctl enable rabbitmq-server >/dev/null 2>&1
    if [ "$RABBITMQ_FRESH" = 1 ]; then
        rmq rabbitmq-plugins --offline enable rabbitmq_management rabbitmq_stream \
            rabbitmq_stream_management >/dev/null
        as_root systemctl restart rabbitmq-server   # new configuration
    else
        as_root systemctl start rabbitmq-server
    fi
    wait_for 120 rmq rabbitmqctl -q await_startup ||
        die "RabbitMQ did not start: journalctl -u rabbitmq-server"
    # online, no restart (a no-op for plugins already enabled)
    rmq rabbitmq-plugins -q enable rabbitmq_management rabbitmq_stream \
        rabbitmq_stream_management >/dev/null
    if [ "$RABBITMQ_FRESH" = 1 ]; then
        # only reachable from localhost anyway, but regency refuses it (D19)
        rmq rabbitmqctl -q delete_user guest >/dev/null 2>&1 || true
    fi
}

install_rabbitmq_deb() {
    # Ubuntu: one repository for every release since 24.04 (noble);
    # Debian: trixie's own Erlang is recent enough.
    if [ "$DISTRO" = ubuntu ]; then rcode=noble; else rcode=trixie; fi
    keyring=/usr/share/keyrings/com.rabbitmq.team.gpg
    apt_key "https://keys.openpgp.org/vks/v1/by-fingerprint/0A9AF2115F4687BD29803A206B73A36E6026DFCA" "$keyring"
    {
        echo "## Team RabbitMQ (written by regency's installer)"
        if [ "$DISTRO" = ubuntu ]; then
            for m in deb1 deb2; do
                echo "deb [arch=amd64 signed-by=$keyring] https://$m.rabbitmq.com/rabbitmq-erlang/ubuntu/$rcode $rcode main"
            done
        fi
        for m in deb1 deb2; do
            echo "deb [arch=amd64 signed-by=$keyring] https://$m.rabbitmq.com/rabbitmq-server/$DISTRO/$rcode $rcode main"
        done
    } | write_file /etc/apt/sources.list.d/rabbitmq.list 0644
    apt_get update >/dev/null
    apt_get install erlang-base erlang-asn1 erlang-crypto erlang-eldap erlang-ftp \
        erlang-inets erlang-mnesia erlang-os-mon erlang-parsetools erlang-public-key \
        erlang-runtime-tools erlang-snmp erlang-ssl erlang-syntax-tools erlang-tftp \
        erlang-tools erlang-xmerl >/dev/null
    apt_get install --fix-missing rabbitmq-server >/dev/null
}

install_rabbitmq_rpm() {
    keys="https://github.com/rabbitmq/signing-keys/releases/download/3.0"
    for k in rabbitmq-release-signing-key.asc cloudsmith.rabbitmq-erlang.E495BB49CC4BBE5B.key \
             cloudsmith.rabbitmq-server.9F4587F226208342.key; do
        as_root rpm --import "$keys/$k"
    done
    {
        echo "# Team RabbitMQ (written by regency's installer); el9 packages serve el10 and Fedora"
        for repo in "modern-erlang erlang \$basearch $keys/cloudsmith.rabbitmq-erlang.E495BB49CC4BBE5B.key" \
                    "modern-erlang-noarch erlang noarch $keys/cloudsmith.rabbitmq-erlang.E495BB49CC4BBE5B.key" \
                    "rabbitmq-el9 rabbitmq \$basearch $keys/cloudsmith.rabbitmq-server.9F4587F226208342.key $keys/rabbitmq-release-signing-key.asc" \
                    "rabbitmq-el9-noarch rabbitmq noarch $keys/cloudsmith.rabbitmq-server.9F4587F226208342.key $keys/rabbitmq-release-signing-key.asc"; do
            # shellcheck disable=SC2086
            set -- $repo
            id="$1"; path="$2"; arch="$3"; shift 3
            cat <<EOF
[$id]
name=$id
baseurl=https://yum1.rabbitmq.com/$path/el/9/$arch
        https://yum2.rabbitmq.com/$path/el/9/$arch
repo_gpgcheck=1
enabled=1
gpgkey=$*
gpgcheck=1
sslverify=1
sslcacert=/etc/pki/tls/certs/ca-bundle.crt
metadata_expire=300
pkg_gpgcheck=1
autorefresh=1
type=rpm-md

EOF
        done
    } | write_file /etc/yum.repos.d/rabbitmq.repo 0644
    as_root dnf -q -y install erlang rabbitmq-server >/dev/null
}

configure_rabbitmq_admin() {
    pw="$(env_get RABBITMQ_ADMIN_PASSWORD)"
    user="$(env_get RABBITMQ_ADMIN_USER)"
    user="${user:-$RABBITMQ_ADMIN}"
    [ -n "$pw" ] || pw="$(random_password)"
    wait_for 60 curl -fsS -o /dev/null http://127.0.0.1:15672/ ||
        die "RabbitMQ's management API does not answer on 127.0.0.1:15672."
    if ! printf 'user = "%s:%s"\n' "$user" "$pw" | curl_auth http://127.0.0.1:15672/api/whoami; then
        say "Creating the RabbitMQ admin account '$user'"
        rmq rabbitmqctl -q delete_user "$user" >/dev/null 2>&1 || true
        # rabbitmqctl cannot read it from stdin through the packages' wrapper:
        # on the command line for the duration of this call
        rmq rabbitmqctl -q add_user "$user" "$pw" >/dev/null
        rmq rabbitmqctl -q set_user_tags "$user" administrator >/dev/null
        rmq rabbitmqctl -q set_permissions -p / "$user" '.*' '.*' '.*' >/dev/null
        printf 'user = "%s:%s"\n' "$user" "$pw" | curl_auth http://127.0.0.1:15672/api/whoami ||
            die "the RabbitMQ admin account '$user' does not work."
    fi
    # saved at once: a later failure must not lose them
    env_set RABBITMQ_ADMIN_USER "$user"
    env_set RABBITMQ_ADMIN_PASSWORD "$pw"
}

# ---------------------------------------------------------------- CouchDB

couchdb_auth_ok() { # <user> <password>
    printf 'user = "%s:%s"\n' "$1" "$2" | curl_auth http://127.0.0.1:5984/_node/_local/_config/couchdb
}

install_couchdb() {
    COUCHDB_USER="$(env_get COUCHDB_ADMIN_USER)"
    COUCHDB_PASSWORD="$(env_get COUCHDB_ADMIN_PASSWORD)"
    if pkg_installed couchdb; then
        COUCHDB_FRESH=0
        say "CouchDB is already installed: reusing it (configuration left as is)"
        if [ -z "$COUCHDB_PASSWORD" ]; then
            # an existing admin given by the user, or our own account
            COUCHDB_USER="${COUCHDB_ADMIN_USER:-regency-admin}"
            COUCHDB_PASSWORD="${COUCHDB_ADMIN_PASSWORD:-$(random_password)}"
        fi
        as_root systemctl enable --now couchdb >/dev/null 2>&1
    else
        COUCHDB_FRESH=1
        COUCHDB_USER="${COUCHDB_USER:-admin}"
        COUCHDB_PASSWORD="${COUCHDB_PASSWORD:-$(random_password)}"
        say "Installing CouchDB (Apache repositories)"
        if [ "$FAMILY" = deb ]; then install_couchdb_deb; else install_couchdb_rpm; fi
        write_file /opt/couchdb/etc/local.d/90-regency.ini 0640 couchdb:couchdb <<'EOF'
; Written by regency's installer: one node, localhost only.
[couchdb]
single_node = true

[chttpd]
bind_address = 127.0.0.1
EOF
        as_root systemctl enable couchdb >/dev/null 2>&1
        as_root systemctl restart couchdb
    fi
    wait_for 90 curl -fsS -o /dev/null http://127.0.0.1:5984/_up ||
        die "CouchDB does not answer on 127.0.0.1:5984: journalctl -u couchdb"

    if ! couchdb_auth_ok "$COUCHDB_USER" "$COUCHDB_PASSWORD"; then
        if [ "$COUCHDB_FRESH" = 0 ] && [ -n "${COUCHDB_ADMIN_PASSWORD:-}" ]; then
            die "COUCHDB_ADMIN_USER/COUCHDB_ADMIN_PASSWORD are refused by CouchDB."
        fi
        say "Creating the CouchDB admin account '$COUCHDB_USER'"
        # CouchDB hashes it at start and writes the hash back to this file
        printf '; regency admin account (regency installer)\n[admins]\n%s = %s\n' \
            "$COUCHDB_USER" "$COUCHDB_PASSWORD" |
            write_file /opt/couchdb/etc/local.d/95-regency-admin.ini 0640 couchdb:couchdb
        as_root systemctl restart couchdb
        wait_for 90 couchdb_auth_ok "$COUCHDB_USER" "$COUCHDB_PASSWORD" ||
            die "the CouchDB admin account '$COUCHDB_USER' does not work: journalctl -u couchdb"
    fi
    env_set COUCHDB_ADMIN_USER "$COUCHDB_USER"
    env_set COUCHDB_ADMIN_PASSWORD "$COUCHDB_PASSWORD"
    # single node: the system databases (`_users`...) must exist
    for db in _users _replicator; do
        printf 'user = "%s:%s"\n' "$COUCHDB_USER" "$COUCHDB_PASSWORD" |
            curl -sS -o /dev/null --max-time 10 -K - -X PUT "http://127.0.0.1:5984/$db" || true
    done
}

install_couchdb_deb() {
    keyring=/usr/share/keyrings/couchdb-archive-keyring.gpg
    apt_key https://couchdb.apache.org/repo/keys.asc "$keyring"
    # the repository may not know a brand-new release yet
    ccode="$OS_CODENAME"
    if ! curl -fsS -o /dev/null "https://apache.jfrog.io/artifactory/couchdb-deb/dists/$ccode/Release"; then
        if [ "$DISTRO" = ubuntu ]; then ccode=noble; else ccode=trixie; fi
        warn "CouchDB has no packages for '$OS_CODENAME' yet: using '$ccode'."
    fi
    echo "deb [signed-by=$keyring] https://apache.jfrog.io/artifactory/couchdb-deb/ $ccode main" |
        write_file /etc/apt/sources.list.d/couchdb.list 0644
    # answers to the package's questions (password on stdin; the package
    # clears it from debconf after use)
    cookie="$(random_password)"
    cat <<EOF | as_root debconf-set-selections
couchdb couchdb/mode select standalone
couchdb couchdb/bindaddress string 127.0.0.1
couchdb couchdb/cookie string $cookie
couchdb couchdb/adminpass password $COUCHDB_PASSWORD
couchdb couchdb/adminpass_again password $COUCHDB_PASSWORD
EOF
    apt_get update >/dev/null
    apt_get install couchdb >/dev/null
}

install_couchdb_rpm() {
    if [ "$DISTRO" = fedora ]; then el=10; else el="$OS_MAJOR"; fi
    write_file /etc/yum.repos.d/couchdb.repo 0644 <<EOF
# Apache CouchDB (written by regency's installer)
[couchdb]
name=couchdb
baseurl=https://apache.jfrog.io/artifactory/couchdb-rpm/el$el/\$basearch/
gpgkey=https://couchdb.apache.org/repo/keys.asc https://couchdb.apache.org/repo/rpm-package-key.asc
gpgcheck=1
repo_gpgcheck=1
enabled=1
EOF
    as_root dnf -q -y install couchdb >/dev/null
    # CouchDB 3 does not start without an admin
    printf '; regency admin account (regency installer)\n[admins]\n%s = %s\n' \
        "$COUCHDB_USER" "$COUCHDB_PASSWORD" |
        write_file /opt/couchdb/etc/local.d/95-regency-admin.ini 0640 couchdb:couchdb
}

# ---------------------------------------------------------------- regency

download_package() {
    if [ -n "$PACKAGE" ]; then
        [ -f "$PACKAGE" ] || die "no such package: $PACKAGE"
        PKG_FILE="$PACKAGE"
        return
    fi
    if [ -n "$VERSION" ]; then
        api="https://api.github.com/repos/$REPO/releases/tags/v${VERSION#v}"
    else
        api="https://api.github.com/repos/$REPO/releases/latest"
    fi
    curl -fsSL -H 'Accept: application/vnd.github+json' "$api" -o "$TMP/release.json" ||
        die "cannot read the release from GitHub ($api)."
    if [ "$FAMILY" = deb ]; then pattern='/regency-all-in-one_[^/]*_amd64\.deb$'
    else pattern='/regency-all-in-one-[^/]*\.x86_64\.rpm$'; fi
    urls="$(grep -o '"browser_download_url": *"[^"]*"' "$TMP/release.json" |
        sed 's/.*"\(https:[^"]*\)"$/\1/')"
    url="$(printf '%s\n' "$urls" | grep "$pattern" | head -n 1 || true)"
    [ -n "$url" ] || die "the release has no regency-all-in-one package for this system."
    name="${url##*/}"
    say "Downloading $name"
    PKG_FILE="$TMP/$name"
    curl -fL --progress-bar "$url" -o "$PKG_FILE" || die "download failed: $url"
    sums="$(printf '%s\n' "$urls" | grep '/SHA256SUMS$' | head -n 1 || true)"
    if [ -n "$sums" ]; then
        curl -fsSL "$sums" -o "$TMP/SHA256SUMS" || die "cannot download $sums"
        expected="$(awk -v n="$name" '$2 == n || $2 == "*" n { print $1 }' "$TMP/SHA256SUMS")"
        actual="$(sha256sum "$PKG_FILE" | cut -d ' ' -f 1)"
        [ -n "$expected" ] && [ "$expected" = "$actual" ] ||
            die "checksum mismatch for $name (expected '$expected', got '$actual')."
    else
        warn "the release publishes no SHA256SUMS: package not checksummed."
    fi
}

install_regency() {
    download_package
    say "Installing regency-all-in-one"
    if [ "$FAMILY" = deb ]; then
        # apt reads it as user _apt: a copy in a directory it can enter
        PKG_DIR="$(as_root mktemp -d)"
        as_root chmod 0755 "$PKG_DIR"
        as_root install -m 0644 "$PKG_FILE" "$PKG_DIR/${PKG_FILE##*/}"
        apt_get install "$PKG_DIR/${PKG_FILE##*/}" >/dev/null
    else
        case "$PKG_FILE" in /*) ;; *) PKG_FILE="$(pwd)/$PKG_FILE" ;; esac
        as_root dnf -q -y install "$PKG_FILE" >/dev/null
    fi
    as_root test -f "$ENV_FILE" || die "$ENV_FILE is missing after installation."
    # what start_regency compares against (restart only when settings change)
    as_root cat "$ENV_FILE" > "$TMP/env.before"
}

configure_regency() {
    say "Writing the RabbitMQ and CouchDB addresses to $ENV_FILE"
    env_set REGENCY_RABBITMQ_URL "amqp://localhost:5672"
    env_set REGENCY_RABBITMQ_STREAM_HOST "localhost"
    env_set RABBITMQ_MANAGEMENT_URL "http://localhost:15672"
    env_set REGENCY_COUCHDB_URL "http://localhost:5984"
    if [ -n "$ADMIN_PASSWORD" ]; then
        if as_root test -e "$SECRETS_DIR/bootstrap-admin"; then
            warn "regency was already initialized: --admin-password ignored (change it in the web UI)."
        elif [ "$(env_get EARLIER_DATA)" = reused ]; then
            warn "the earlier installation's data is reused: --admin-password ignored (its admin keeps its password)."
        else
            env_set REGENCY_ADMIN_PASSWORD "$ADMIN_PASSWORD"
        fi
    fi
    configure_tls_names
    as_root chown root:regency "$ENV_FILE"
    as_root chmod 0640 "$ENV_FILE"
    if as_root cat "$ENV_FILE" | cmp -s - "$TMP/env.before"; then ENV_CHANGED=0; else ENV_CHANGED=1; fi
    install_own_certificate
    rm -f "$TMP/env.before"
}

# TLS_NAMES in the env file = the names it had + --tls-names; when one is new,
# the server certificate is deleted: regency-aio signs a new one with the same
# CA at the next start (the env file changed, so start_regency restarts it)
configure_tls_names() {
    [ -n "$TLS_NAMES" ] || return 0
    current="$(env_get TLS_NAMES)"
    merged="$current"
    added=""
    for name in $(printf '%s' "$TLS_NAMES" | tr ',' ' '); do
        case ",$merged," in
            *",$name,"*) ;;
            *) merged="${merged:+$merged,}$name"; added="${added:+$added, }$name" ;;
        esac
    done
    [ -n "$added" ] || return 0
    say "Adding $added to the web UI's certificate"
    env_set TLS_NAMES "$merged"
    as_root rm -f "$TLS_DIR/agent-gateway.pem" "$TLS_DIR/agent-gateway.key"
}

# --tls-cert / --tls-key: copied where regency-aio looks for them at every
# start; a changed certificate restarts regency
install_own_certificate() {
    [ -n "$TLS_CERT" ] || return 0
    if have openssl; then
        openssl x509 -in "$TLS_CERT" -noout 2>/dev/null ||
            die "--tls-cert $TLS_CERT: not a PEM certificate."
        openssl pkey -in "$TLS_KEY" -passin pass: -noout 2>/dev/null ||
            die "--tls-key $TLS_KEY: not an unencrypted PEM private key."
        cert_key="$(openssl x509 -in "$TLS_CERT" -noout -pubkey | openssl sha256)"
        key_key="$(openssl pkey -in "$TLS_KEY" -passin pass: -pubout | openssl sha256)"
        [ "$cert_key" = "$key_key" ] || die "--tls-key $TLS_KEY does not match the certificate $TLS_CERT."
        openssl x509 -in "$TLS_CERT" -noout -checkend 0 >/dev/null ||
            die "--tls-cert $TLS_CERT has expired."
    fi
    if as_root cmp -s "$TLS_CERT" "$OWN_TLS_DIR/web.pem" && as_root cmp -s "$TLS_KEY" "$OWN_TLS_DIR/web.key"; then
        return 0
    fi
    say "Installing your certificate for the web UI in $OWN_TLS_DIR"
    as_root install -d -m 0750 -o root -g regency "$OWN_TLS_DIR"
    as_root install -m 0644 -o root -g regency "$TLS_CERT" "$OWN_TLS_DIR/web.pem"
    as_root install -m 0640 -o root -g regency "$TLS_KEY" "$OWN_TLS_DIR/web.key"
    ENV_CHANGED=1
}

start_regency() {
    if as_root test -e "$SECRETS_DIR/bootstrap-admin"; then FIRST_START=0; else FIRST_START=1; fi
    as_root systemctl enable regency-all-in-one >/dev/null 2>&1
    if as_root systemctl is-active --quiet regency-all-in-one; then
        if [ "$ENV_CHANGED" = 1 ]; then
            say "Restarting regency (new settings)"
            as_root systemctl restart regency-all-in-one
        fi
    else
        say "Starting regency"
        as_root systemctl start regency-all-in-one
    fi
    if [ "$FIRST_START" = 1 ]; then
        say "Waiting for regency to be ready (first start: accounts, queues, databases)..."
    else
        say "Waiting for regency to be ready..."
    fi
    if ! wait_for 300 curl -fsS -o /dev/null http://127.0.0.1:9094/readyz; then
        as_root journalctl -u regency-all-in-one -n 30 --no-pager >&2 || true
        die "regency is not ready after 5 minutes (log above; full: journalctl -u regency-all-in-one)."
    fi
    # applied at first start (kept in $SECRETS_DIR): no copy left in clear
    if [ -n "$(env_get REGENCY_ADMIN_PASSWORD)" ] && as_root test -e "$SECRETS_DIR/bootstrap-admin"; then
        env_unset REGENCY_ADMIN_PASSWORD
    fi
}

summary() {
    host=""
    if as_root test -e "$OWN_TLS_DIR/web.pem" && have openssl; then
        # the first DNS name of your certificate
        host="$(as_root openssl x509 -in "$OWN_TLS_DIR/web.pem" -noout -ext subjectAltName 2>/dev/null |
            tr ',' '\n' | sed -n 's/^ *DNS://p' | grep -v '^\*' | head -n 1 || true)"
    fi
    [ -n "$host" ] || host="$(env_get TLS_NAMES | cut -d , -f 1)"
    [ -n "$host" ] || host="$(hostname -f 2>/dev/null || hostname)"
    echo
    say "regency is running."
    echo
    scheme=https
    [ "$(env_get PLAIN_HTTP)" = true ] && scheme=http
    echo "  Web UI:       $scheme://$host:8080   (user: admin)"
    if [ "$(env_get EARLIER_DATA)" = reused ]; then
        echo "  Password:     the earlier installation's (its data was reused; not the one in"
        echo "                $SECRETS_DIR/bootstrap-admin)"
    elif [ "$FIRST_START" = 1 ]; then
        if [ -n "$ADMIN_PASSWORD" ]; then
            echo "  Password:     the one you chose (--admin-password)"
        else
            pw="$(as_root cat "$SECRETS_DIR/bootstrap-admin" 2>/dev/null || true)"
            echo "  Password:     ${BOLD}$pw${RESET}   (shown once: change it after logging in)"
        fi
    else
        echo "  Password:     unchanged (initial one in $SECRETS_DIR/bootstrap-admin)"
    fi
    echo "  Add hosts:    $scheme://$host:8080/hosts  (button \"Add host\")"
    echo "                (over SSH: the runner's key to authorize; regops agents:"
    echo "                 enrollment token, CA and configuration, agent-gateway https://$host:8443)"
    echo
    echo "  Logs:         journalctl -u regency-all-in-one -f"
    echo "  Settings:     $ENV_FILE, /etc/regency/<service>.toml"
    echo "  Docs:         https://github.com/$REPO"
    echo
    if have firewall-cmd && as_root firewall-cmd --state >/dev/null 2>&1; then
        echo "  firewalld is active: to reach regency from other machines,"
        echo "    sudo firewall-cmd --permanent --add-port=8080/tcp --add-port=8443/tcp && sudo firewall-cmd --reload"
        echo
    fi
    if [ "$scheme" = https ] && as_root test -e "$OWN_TLS_DIR/web.pem"; then
        echo "  Certificate:  yours ($OWN_TLS_DIR/web.pem)"
        echo
        warn "single-node setup at security level 1 (no SSH host key checks, localhost"
        echo "         links in clear text): for trials and labs. See the docs' Security levels." >&2
    elif [ "$scheme" = https ]; then
        echo "  Certificate:  issued by regency's own CA ($TLS_DIR/ca.pem): your browser"
        echo "                warns at the first visit. Check the fingerprint it shows:"
        fp=""
        if have openssl; then
            fp="$(as_root openssl x509 -in "$TLS_DIR/agent-gateway.pem" -noout -fingerprint -sha256 2>/dev/null |
                sed 's/.*=//' || true)"
        fi
        echo "                ${fp:-(install openssl to print it: openssl x509 -in $TLS_DIR/agent-gateway.pem -noout -fingerprint -sha256)}"
        echo "                or import ca.pem into your browser / system trust store."
        echo
        warn "single-node setup at security level 1 (no SSH host key checks, localhost"
        echo "         links in clear text): for trials and labs. See the docs' Security levels." >&2
    else
        warn "PLAIN_HTTP=true: the web UI is served WITHOUT TLS on port 8080; keep it on a"
        echo "         trusted network or behind a TLS proxy." >&2
    fi
}

# ------------------------------------------------------ regency's data in brokers

# couch <method> <path>: as the CouchDB admin (COUCHDB_USER / COUCHDB_PASSWORD)
couch() {
    printf 'user = "%s:%s"\n' "$COUCHDB_USER" "$COUCHDB_PASSWORD" |
        curl -fsS --max-time 60 -K - -X "$1" "http://127.0.0.1:5984$2"
}

couch_status() { # <path>: HTTP status of a GET as the CouchDB admin
    printf 'user = "%s:%s"\n' "$COUCHDB_USER" "$COUCHDB_PASSWORD" |
        curl -s -o /dev/null -w '%{http_code}' --max-time 10 -K - "http://127.0.0.1:5984$1" || true
}

# regency's databases and accounts in CouchDB (left running); not the admin
# account the installer uses
delete_couchdb_data() {
    for db in $(couch GET /_all_dbs | tr -d '[]"' | tr , '\n' | grep '^regency_' || true); do
        couch DELETE "/$db" >/dev/null
    done
    couch GET /_users/_all_docs |
        grep -o '"id":"org.couchdb.user:regency-[^"]*","key":"[^"]*","value":{"rev":"[^"]*"' |
        sed 's/"id":"\([^"]*\)".*"rev":"\([^"]*\)"/\1?rev=\2/' |
        while read -r doc; do couch DELETE "/_users/$doc" >/dev/null; done
}

# regency's accounts, queues, streams and exchanges in RabbitMQ (left
# running); not the admin account the installer uses
delete_rabbitmq_data() {
    admin="$(env_get RABBITMQ_ADMIN_USER)"; admin="${admin:-$RABBITMQ_ADMIN}"
    for u in $(rmq rabbitmqctl -q list_users --no-table-headers | awk '$1 ~ /^regency-/ {print $1}'); do
        [ "$u" = "$admin" ] || rmq rabbitmqctl -q delete_user "$u" >/dev/null
    done
    for q in $(rmq rabbitmqctl -q list_queues name --no-table-headers |
            grep -E '^(regency|scheduler|runner|sourcesync|notifier)\.' || true); do
        rmq rabbitmqctl -q delete_queue "$q" >/dev/null
    done
    pw="$(env_get RABBITMQ_ADMIN_PASSWORD)"
    for x in $(rmq rabbitmqctl -q list_exchanges name --no-table-headers | grep '^regency\.' || true); do
        printf 'user = "%s:%s"\n' "$admin" "$pw" |
            curl -fsS -o /dev/null --max-time 10 -K - -X DELETE "http://127.0.0.1:15672/api/exchanges/%2F/$x"
    done
}

# ------------------------------------------------- data of an earlier installation

# CouchDB holds regency's data but its secrets (bootstrap admin password,
# keys, CA) are gone: regencyctl init keeps the earlier accounts, so the
# admin password generated now would not sign in. Ask what to do with it.
handle_earlier_data() {
    as_root test -e "$SECRETS_DIR/bootstrap-admin" && return 0
    [ "$(couch_status /regency_users)" = 200 ] || return 0
    echo
    warn "CouchDB still holds the data of an earlier regency installation (hosts, assignments,"
    echo "         job history, accounts...), but its secrets ($SECRETS_DIR) are gone." >&2
    choice="$DATA_CHOICE"
    if [ -z "$choice" ]; then
        echo
        echo "  Reuse it (default): everything comes back, except what depended on the lost"
        echo "  secrets:"
        echo "    - the admin password stays the earlier installation's;"
        echo "    - second factors (2FA) cannot be checked any more: an admin resets them"
        echo "      (if admin had one, choose Delete);"
        echo "    - regops agents enroll again, hosts authorize the new runner SSH key,"
        echo "      browsers and agents trust the new CA."
        echo "  Delete it: start from scratch (regency's databases, accounts and queues in"
        echo "  CouchDB and RabbitMQ are deleted for good)."
        echo
        if has_tty; then
            while [ -z "$choice" ]; do
                case "$(ask "Reuse the earlier data? [R]euse / [d]elete: ")" in
                    ""|r|R|reuse|Reuse) choice=reuse ;;
                    d|D|delete|Delete) choice=delete ;;
                    *) echo "Answer r (reuse) or d (delete)." ;;
                esac
            done
        else
            choice=reuse
            warn "no terminal to ask on: reusing it (run again with --delete-data to start from scratch)."
        fi
    fi
    if [ "$choice" = delete ]; then
        say "Deleting the earlier installation's data"
        as_root systemctl stop regency-all-in-one >/dev/null 2>&1 || true
        delete_couchdb_data
        delete_rabbitmq_data
        env_unset EARLIER_DATA
    else
        say "Reusing the earlier installation's data"
        env_set EARLIER_DATA reused
    fi
}

# ---------------------------------------------------------------- uninstall

remove_regency_package() { # <purge: 0|1>
    pkg_installed regency-all-in-one || return 0
    if [ "$FAMILY" = deb ]; then
        if [ "$1" = 1 ]; then apt_get purge regency-all-in-one >/dev/null
        else apt_get remove regency-all-in-one >/dev/null; fi
    else
        as_root dnf -q -y remove regency-all-in-one >/dev/null
        if [ "$1" = 0 ]; then
            # rpm saves edited configuration files aside: put them back
            as_root sh -c 'for f in /etc/regency/*.rpmsave; do
                [ -e "$f" ] && mv -f "$f" "${f%.rpmsave}"; done; true'
        fi
    fi
}

uninstall_keep_data() {
    if pkg_installed regency-all-in-one; then
        say "Removing regency (its configuration, secrets and data are kept)"
        remove_regency_package 0
    else
        say "regency-all-in-one is not installed"
    fi
    echo
    say "regency is removed. Kept:"
    echo "  /etc/regency        configuration (RabbitMQ and CouchDB admin credentials included)"
    echo "  /var/lib/regency    secrets, CA, runner SSH key, Git clones"
    echo "  RabbitMQ, CouchDB   still running, with regency's data"
    echo
    echo "  Back:             run the installer again (same data, same admin password)"
    echo "  Delete for good:  curl -fsSL https://github.com/$REPO/releases/latest/download/install.sh | sh -s -- --uninstall --delete-data"
}

remove_rabbitmq() {
    as_root systemctl disable --now rabbitmq-server >/dev/null 2>&1 || true
    if [ "$FAMILY" = deb ]; then
        erlang="$(dpkg-query -W -f='${Package} ${Status}\n' 'erlang-*' 2>/dev/null |
            awk '/ok installed/ {print $1}' | tr '\n' ' ')"
        # shellcheck disable=SC2086
        apt_get purge rabbitmq-server $erlang >/dev/null
        as_root rm -f /etc/apt/sources.list.d/rabbitmq.list /usr/share/keyrings/com.rabbitmq.team.gpg
    else
        as_root dnf -q -y remove rabbitmq-server erlang >/dev/null
        as_root rm -f /etc/yum.repos.d/rabbitmq.repo
    fi
    as_root rm -rf /var/lib/rabbitmq /etc/rabbitmq /var/log/rabbitmq
    as_root userdel rabbitmq >/dev/null 2>&1 || true
    as_root groupdel rabbitmq >/dev/null 2>&1 || true
}

remove_couchdb() {
    as_root systemctl disable --now couchdb >/dev/null 2>&1 || true
    if [ "$FAMILY" = deb ]; then
        echo PURGE | as_root debconf-communicate couchdb >/dev/null 2>&1 || true
        apt_get purge couchdb >/dev/null
        as_root rm -f /etc/apt/sources.list.d/couchdb.list /usr/share/keyrings/couchdb-archive-keyring.gpg
    else
        as_root dnf -q -y remove couchdb >/dev/null
        as_root rm -f /etc/yum.repos.d/couchdb.repo
    fi
    # /opt/couchdb/data is a link to /var/lib/couchdb
    as_root rm -rf /opt/couchdb /var/lib/couchdb /var/log/couchdb /etc/couchdb
    as_root userdel couchdb >/dev/null 2>&1 || true
    as_root groupdel couchdb >/dev/null 2>&1 || true
}

uninstall_delete_data() {
    # 1 = installed by this script (its own configuration file is there),
    # 0 = there before it, 2 = not installed
    OWN_RABBITMQ=0; OWN_COUCHDB=0
    as_root test -e /etc/rabbitmq/conf.d/90-regency.conf && OWN_RABBITMQ=1
    as_root test -e /opt/couchdb/etc/local.d/90-regency.ini && OWN_COUCHDB=1
    pkg_installed rabbitmq-server || OWN_RABBITMQ=2
    pkg_installed couchdb || OWN_COUCHDB=2
    echo
    echo "This deletes, for good:"
    echo "  - regency: its package, /etc/regency, /var/lib/regency (secrets, CA, runner SSH key)"
    case "$OWN_RABBITMQ" in
        1) echo "  - RabbitMQ, installed by regency's installer, with all its data" ;;
        0) echo "  - regency's accounts, queues and exchanges in RabbitMQ (kept running)" ;;
    esac
    case "$OWN_COUCHDB" in
        1) echo "  - CouchDB, installed by regency's installer, with all its data" ;;
        0) echo "  - regency's databases and accounts in CouchDB (kept running)" ;;
    esac
    echo "Managed hosts keep authorizing the runner's SSH key (the line ending with"
    echo "regency-runner-default in their authorized_keys); regops agents keep running."
    echo
    if [ "$ASSUME_YES" = 0 ]; then
        has_tty || die "no terminal to confirm on: add --yes to delete everything."
        [ "$(ask "Type 'delete' to go on: ")" = delete ] || die "nothing deleted."
    fi

    as_root systemctl disable --now regency-all-in-one >/dev/null 2>&1 || true
    COUCHDB_USER="$(env_get COUCHDB_ADMIN_USER)"
    COUCHDB_PASSWORD="$(env_get COUCHDB_ADMIN_PASSWORD)"
    if [ "$OWN_RABBITMQ" = 0 ]; then
        say "Deleting regency's accounts, queues and exchanges in RabbitMQ"
        if [ -n "$(env_get RABBITMQ_ADMIN_PASSWORD)" ]; then
            delete_rabbitmq_data
            # the admin account added by the installer, last (used above)
            admin="$(env_get RABBITMQ_ADMIN_USER)"; admin="${admin:-$RABBITMQ_ADMIN}"
            if [ "$admin" = "$RABBITMQ_ADMIN" ]; then
                rmq rabbitmqctl -q delete_user "$admin" >/dev/null 2>&1 || true
            fi
        else
            warn "no RabbitMQ admin credentials in $ENV_FILE: regency's RabbitMQ objects are left (see Uninstall in the docs)."
        fi
    fi
    if [ "$OWN_COUCHDB" = 0 ]; then
        say "Deleting regency's databases and accounts in CouchDB"
        if [ -n "$COUCHDB_PASSWORD" ]; then
            delete_couchdb_data
            # the admin account added by the installer, last (used above)
            if as_root test -e /opt/couchdb/etc/local.d/95-regency-admin.ini; then
                couch DELETE "/_node/_local/_config/admins/$COUCHDB_USER" >/dev/null || true
                as_root rm -f /opt/couchdb/etc/local.d/95-regency-admin.ini
            fi
        else
            warn "no CouchDB admin credentials in $ENV_FILE: regency's databases are left (see Uninstall in the docs)."
        fi
    fi

    say "Removing regency"
    remove_regency_package 1
    as_root rm -rf /var/lib/regency /etc/regency
    as_root userdel regency >/dev/null 2>&1 || true
    as_root groupdel regency >/dev/null 2>&1 || true
    if [ "$OWN_RABBITMQ" = 1 ]; then
        say "Removing RabbitMQ and its data"
        remove_rabbitmq
    fi
    if [ "$OWN_COUCHDB" = 1 ]; then
        say "Removing CouchDB and its data"
        remove_couchdb
    fi
    [ "$FAMILY" = rpm ] || apt_get update >/dev/null
    echo
    say "regency and its data are deleted."
}

# ---------------------------------------------------------------- main

main() {
    VERSION="${REGENCY_VERSION:-}"
    PACKAGE="${REGENCY_PACKAGE:-}"
    ADMIN_PASSWORD="${REGENCY_ADMIN_PASSWORD:-}"
    TLS_NAMES="${REGENCY_TLS_NAMES:-}"
    TLS_CERT="${REGENCY_TLS_CERT:-}"
    TLS_KEY="${REGENCY_TLS_KEY:-}"
    START=1
    UNINSTALL=0
    DATA_CHOICE=""
    ASSUME_YES=0
    while [ $# -gt 0 ]; do
        case "$1" in
            --version) [ $# -ge 2 ] || die "--version needs a value"; VERSION="$2"; shift 2 ;;
            --version=*) VERSION="${1#*=}"; shift ;;
            --package) [ $# -ge 2 ] || die "--package needs a value"; PACKAGE="$2"; shift 2 ;;
            --package=*) PACKAGE="${1#*=}"; shift ;;
            --admin-password) [ $# -ge 2 ] || die "--admin-password needs a value"; ADMIN_PASSWORD="$2"; shift 2 ;;
            --admin-password=*) ADMIN_PASSWORD="${1#*=}"; shift ;;
            --tls-names) [ $# -ge 2 ] || die "--tls-names needs a value"; TLS_NAMES="$2"; shift 2 ;;
            --tls-names=*) TLS_NAMES="${1#*=}"; shift ;;
            --tls-cert) [ $# -ge 2 ] || die "--tls-cert needs a file"; TLS_CERT="$2"; shift 2 ;;
            --tls-cert=*) TLS_CERT="${1#*=}"; shift ;;
            --tls-key) [ $# -ge 2 ] || die "--tls-key needs a file"; TLS_KEY="$2"; shift 2 ;;
            --tls-key=*) TLS_KEY="${1#*=}"; shift ;;
            --no-start) START=0; shift ;;
            --reuse-data) DATA_CHOICE=reuse; shift ;;
            --delete-data) DATA_CHOICE=delete; shift ;;
            --uninstall) UNINSTALL=1; shift ;;
            -y|--yes) ASSUME_YES=1; shift ;;
            -h|--help) usage; exit 0 ;;
            *) die "unknown option: $1 (see --help)" ;;
        esac
    done
    case "$ADMIN_PASSWORD" in
        *"'"*|*'"'*|*'\'*) die "the admin password must not contain quotes or backslashes." ;;
    esac
    if [ -n "$ADMIN_PASSWORD" ] && [ "${#ADMIN_PASSWORD}" -lt 8 ]; then
        die "the admin password must have at least 8 characters."
    fi
    TLS_NAMES="$(printf '%s' "$TLS_NAMES" | tr -d ' ' | tr 'A-Z' 'a-z')"
    case "$TLS_NAMES" in
        *[!a-z0-9.:,-]*) die "--tls-names: DNS names or IP addresses, comma separated (got '$TLS_NAMES')." ;;
    esac
    if [ -n "$TLS_CERT$TLS_KEY" ]; then
        [ -n "$TLS_CERT" ] && [ -n "$TLS_KEY" ] || die "--tls-cert and --tls-key go together."
        [ -r "$TLS_CERT" ] || die "--tls-cert: cannot read $TLS_CERT."
        [ -r "$TLS_KEY" ] || die "--tls-key: cannot read $TLS_KEY."
        case "$TLS_CERT" in /*) ;; *) TLS_CERT="$(pwd)/$TLS_CERT" ;; esac
        case "$TLS_KEY" in /*) ;; *) TLS_KEY="$(pwd)/$TLS_KEY" ;; esac
    fi
    have curl || die "curl is required."
    if [ "$UNINSTALL" = 1 ]; then
        detect_system
        setup_privileges
        TMP="$(mktemp -d)"
        trap 'rm -rf "$TMP"' EXIT
        trap 'exit 130' INT TERM
        if [ "$DATA_CHOICE" = delete ]; then uninstall_delete_data; else uninstall_keep_data; fi
        return
    fi

    detect_system
    setup_privileges
    # files created for RabbitMQ/CouchDB must be readable by their services
    # (through sudo, a stricter umask of the user would apply too)
    umask 022
    TMP="$(mktemp -d)"   # 0700: holds credentials while they are written
    PKG_DIR=""
    trap 'status=$?; rm -rf "$TMP"; [ -z "$PKG_DIR" ] || as_root rm -rf "$PKG_DIR"
        [ "$status" = 0 ] || printf "%sInstallation failed (above). Fix the cause and run the script again: it resumes.%s\n" "$RED" "$RESET" >&2' EXIT
    trap 'exit 130' INT TERM

    say "Installing regency all-in-one on ${OS_PRETTY_NAME:-$OS_ID}"
    install_prerequisites
    # first: its env file keeps the credentials created below
    install_regency
    install_rabbitmq
    configure_rabbitmq_admin
    install_couchdb
    handle_earlier_data
    configure_regency
    if [ "$START" = 0 ]; then
        say "Installed. Start it with: sudo systemctl enable --now regency-all-in-one"
        return
    fi
    start_regency
    summary
}

main "$@"
