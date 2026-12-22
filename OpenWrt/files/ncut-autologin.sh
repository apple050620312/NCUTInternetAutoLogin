#!/bin/sh
# OpenWrt shell service. Credentials are passed to curl through private files.
set -u
umask 077
export LC_ALL=C
DEFAULT_CONNECTIVITY_URL='https://cloudflare-dns.com/dns-query?name=example.com&type=A'
CONNECTIVITY_URL=${NCUT_CONNECTIVITY_URL:-$DEFAULT_CONNECTIVITY_URL}
DISCOVERY_URL=${NCUT_PROBE:-http://www.gstatic.com/generate_204}
GATEWAY_FILE=${NCUT_GATEWAY_FILE:-/etc/ncut-autologin.gateway}
WORK=$(mktemp -d "${TMPDIR:-/tmp}/ncut-login.XXXXXX") || exit 1
CR=$(printf '\r')
SLEEP_PID=
trap 'if [ -n "$SLEEP_PID" ]; then kill "$SLEEP_PID" 2>/dev/null || :; fi; rm -rf "$WORK"' EXIT
trap 'exit 0' INT TERM

log() {
    printf '%s\n' "$1"
    logger -t ncut-autologin "$1" 2>/dev/null || :
}

request() {
    response=$(curl --disable --silent --show-error --globoff \
        --connect-timeout 4 --max-time 12 --max-filesize 262144 \
        --proto '=http,https' --noproxy '*' \
        --header 'Cache-Control: no-cache' \
        --cookie "$WORK/cookies" --cookie-jar "$WORK/cookies" \
        --output "$WORK/page" --write-out '%{http_code}\n%{url_effective}\n%{redirect_url}\n' \
        "$@" 2>"$WORK/error") || return 1
    {
        IFS= read -r HTTP_CODE
        IFS= read -r EFFECTIVE
        IFS= read -r LOCATION || :
    } <<EOF
$response
EOF
    # Native Windows curl writes CRLF in the local protocol fixtures.
    HTTP_CODE=${HTTP_CODE%"$CR"}
    EFFECTIVE=${EFFECTIVE%"$CR"}
    LOCATION=${LOCATION%"$CR"}
}

connectivity_online() {
    if [ "$CONNECTIVITY_URL" = "$DEFAULT_CONNECTIVITY_URL" ]; then
        # Verify the certificate's DNS name on older OpenWrt TLS libraries.
        set -- --resolve cloudflare-dns.com:443:1.1.1.1
    else
        origin "$CONNECTIVITY_URL" >/dev/null || return 1
    fi
    connectivity_response=$(curl --disable --silent --show-error --globoff \
        --connect-timeout 4 --max-time 4 --max-filesize 65536 \
        --proto '=http,https' --noproxy '*' \
        --header 'Cache-Control: no-cache' --header 'Accept: application/dns-json' \
        --output "$WORK/dns.json" --write-out '%{http_code}\n%{content_type}\n' \
        "$@" -- "$CONNECTIVITY_URL" 2>"$WORK/error") || return 1
    {
        IFS= read -r connectivity_code
        IFS= read -r content_type || :
    } <<EOF
$connectivity_response
EOF
    [ "${connectivity_code%"$CR"}" = 200 ] || return 1
    media_type=$(printf '%s\n' "${content_type%%;*}" | awk '
        { sub(/^[[:space:]]+/, ""); sub(/[[:space:]]+$/, ""); print tolower($0) }
    ')
    [ "$media_type" = application/dns-json ] || return 1
    [ "$(jsonfilter -i "$WORK/dns.json" -t '@.Status' -e '@.Status' 2>/dev/null)" = 'int
0' ]
}

origin() {
    case "$1" in http://*|https://*) ;; *) return 1 ;; esac
    case "$1" in *\\*|*[[:space:][:cntrl:]]*) return 1 ;; esac
    authority=${1#*://}
    authority=${authority%%[/?#]*}
    case "$authority" in ''|*@*|*%*) return 1 ;; esac
    case "$1" in http://*) authority=${authority%:80} ;; https://*) authority=${authority%:443} ;; esac
    # URL authorities use ASCII case folding. BusyBox 1.30 misaligns tr's case classes.
    # shellcheck disable=SC2018,SC2019
    printf '%s://%s\n' "${1%%://*}" "$authority" | tr 'A-Z' 'a-z'
}

url_path() {
    address=${1#*://}
    case "$address" in
        */*) printf '/%s\n' "${address#*/}" ;;
        *) printf '/\n' ;;
    esac
}

resolve_url() {
    case "$1" in
        http://*|https://*) printf '%s\n' "$1" ;;
        ''|//*|*://*) return 1 ;;
        /*)
            base_origin=$(origin "$2") || return 1
            printf '%s%s\n' "$base_origin" "$1"
            ;;
        *) base=${2%%\?*}; printf '%s/%s\n' "${base%/*}" "$1" ;;
    esac
}

decode_html() {
    sed 's/&quot;/"/g; s/&#39;/'"'"'/g; s/&amp;/\&/g'
}

script_redirect() {
    sed -nE "s/.*location[[:space:]]*(\\.href[[:space:]]*=|=|\\.(assign|replace)[[:space:]]*\\()[[:space:]]*['\"]([^'\"]+)['\"].*/\\3/p" \
        "$WORK/page" | head -n 1 | decode_html
}

is_challenge() {
    case "$(url_path "$1")" in /fgtauth\??*|/login\??*) return 0 ;; esac
    return 1
}

get_page() {
    request_url=$1
    redirect_origin=$2
    redirects=0
    remaining_time=4
    redirect_deadline=$(($(uptime_seconds) + remaining_time))
    while request --max-time "$remaining_time" -- "$request_url"; do
        [ -n "$LOCATION" ] || return 0
        if [ -n "$redirect_origin" ]; then
            [ "$(origin "$LOCATION")" = "$redirect_origin" ] || return 1
        elif is_challenge "$LOCATION"; then
            # Keep the portal URL even if its first login page is unavailable.
            return 0
        fi
        remaining_time=$((redirect_deadline - $(uptime_seconds)))
        [ "$redirects" -lt 5 ] && [ "$remaining_time" -gt 0 ] || return 1
        redirects=$((redirects + 1))
        request_url=$LOCATION
    done
    return 1
}

discover_form() {
    get_page "$DISCOVERY_URL" "" || return 1
    discovered=$EFFECTIVE
    if [ -n "$LOCATION" ]; then
        discovered=$LOCATION
    elif ! is_challenge "$discovered"; then
        discovered=$(resolve_url "$(script_redirect)" "$EFFECTIVE") || return 1
    fi
    is_challenge "$discovered" || return 1
    discovered_origin=$(origin "$discovered") || return 1
    [ -z "$PINNED_GATEWAY" ] || [ "$discovered_origin" = "$PINNED_GATEWAY" ] || return 1
    STATUS=needs_login
    if [ "$discovered" != "$EFFECTIVE" ] && ! get_page "$discovered" "$discovered_origin"; then
        HTTP_CODE=000
    fi
    if ! parse_form "$discovered_origin" && ! direct_form "$discovered_origin"; then
        return 1
    fi
    remember_gateway "$discovered_origin"
}

probe() {
    STATUS=unstable
    FORM_READY=0
    if connectivity_online; then
        STATUS=online
        return 0
    fi
    [ "$VALID_GATEWAY" = 1 ] || return 0
    if direct_form "$GATEWAY" || discover_form; then
        STATUS=needs_login
        FORM_READY=1
    fi
}

attribute() {
    sed -nE "s/.*[[:space:]]$1[[:space:]]*=[[:space:]]*\"([^\"]*)\".*/\\1/p; t; s/.*[[:space:]]$1[[:space:]]*=[[:space:]]*'([^']*)'.*/\\1/p" \
        | head -n 1 | decode_html
}

parse_form() {
    [ "$(origin "$EFFECTIVE")" = "$1" ] || return 1
    case "$HTTP_CODE" in 2??) ;; *) return 1 ;; esac
    # The portal form uses quoted attributes. Split the HTML into tags so wrapped
    # attributes work across BusyBox and other awk implementations.
    awk -v RS='<' -v apostrophe="'" '
        {
            gsub(/[\r\n]/, " ")
            tag = tolower($0)
            if (tag ~ /^title[[:space:]>]/ &&
                index(substr($0, index($0, ">") + 1), "勤益科技大學")) ncut = 1
            if (tag ~ /^form[[:space:]>]/) {
                in_form = 1
                form = ""
                account = secret = 0
            }
            if (!in_form) next
            form = form "<" $0 "\n"
            if (tag ~ /^input[[:space:]]/) {
                gsub(apostrophe, "\"", tag)
                if (tag ~ /[[:space:]]name[[:space:]]*=[[:space:]]*"username"/) account = 1
                if (tag ~ /[[:space:]]name[[:space:]]*=[[:space:]]*"password"/) secret = 1
            }
            if (tag ~ /^\/form[[:space:]>]/) {
                if (account && secret && !login) login = form
                in_form = 0
            }
        }
        END { if (ncut && login) printf "%s", login }
    ' "$WORK/page" > "$WORK/form"
    [ -s "$WORK/form" ] || return 1
    FORM_URL=$EFFECTIVE
    MAGIC=$(grep -iE "^<input.*[[:space:]]name[[:space:]]*=[[:space:]]*['\"]magic['\"]" "$WORK/form" | attribute value)
    if [ -z "$MAGIC" ]; then
        case "$(url_path "$FORM_URL")" in
            /fgtauth\?*)
                MAGIC=${FORM_URL#*\?}
                MAGIC=${MAGIC%%&*}
                case "$MAGIC" in *=*) return 1 ;; esac
                ;;
        esac
    fi
    [ -n "$MAGIC" ] || return 1
    RETURN_URL=$(grep -iE "^<input.*[[:space:]]name[[:space:]]*=[[:space:]]*['\"]4Tredir['\"]" "$WORK/form" | attribute value)
    action=$(head -n 1 "$WORK/form" | attribute action)
    TARGET=$(resolve_url "${action:-/}" "$FORM_URL") || return 1
    case "$(url_path "$TARGET")" in /logout|/logout\?*) return 1 ;; esac
    [ "$(origin "$TARGET")" = "$1" ]
}

direct_form() {
    [ -n "$1" ] || return 1
    marker=$(hexdump -n 8 -e '8/1 "%02x"' /dev/urandom) || return 1
    [ "${#marker}" -eq 16 ] || return 1
    get_page "$1/login?$marker" "$1" && parse_form "$1"
}

submit_form() {
    RENEWED=0
    form_origin=$(origin "$FORM_URL") || return 0
    printf '%s' "$USERNAME" > "$WORK/username"
    printf '%s' "$PASSWORD" > "$WORK/password"
    printf '%s' "$MAGIC" > "$WORK/magic"
    printf '%s' "${RETURN_URL:-$CONNECTIVITY_URL}" > "$WORK/return-url"
    keepalive=
    # Make any follow-up request a separate GET, so a 307 cannot forward the form body.
    if request --header "Origin: $form_origin" --referer "$FORM_URL" \
        --data-urlencode "4Tredir@$WORK/return-url" --data-urlencode "magic@$WORK/magic" \
        --data-urlencode "username@$WORK/username" --data-urlencode "password@$WORK/password" "$TARGET"; then
        case "$HTTP_CODE" in
            2??) keepalive=$(resolve_url "$(script_redirect)" "$EFFECTIVE") || keepalive= ;;
            3??) keepalive=$LOCATION ;;
        esac
    fi
    rm -f "$WORK/password" "$WORK/username" "$WORK/magic" "$WORK/return-url"
    case "$(url_path "$keepalive")" in /keepalive\??*) ;; *) return 0 ;; esac
    [ "$(origin "$keepalive")" = "$form_origin" ] || return 0
    request --max-time 4 --referer "$TARGET" "$keepalive" || return 0
    case "$HTTP_CODE" in
        2??) if grep -qi '/logout?' "$WORK/page"; then RENEWED=1; fi ;;
    esac
}

verify_online() {
    for retry_delay in 0 1 1; do
        if [ "$retry_delay" -ne 0 ]; then sleep "$retry_delay"; fi
        if connectivity_online; then return 0; fi
    done
    return 1
}

recover() {
    [ "$STATUS" != online ] || return 0
    if [ -z "$USERNAME" ] || [ -z "$PASSWORD" ]; then
        if [ "$STATUS" = needs_login ] || [ -n "$GATEWAY" ]; then STATUS=missing_credentials; fi
        return 0
    fi
    if [ "$FORM_READY" != 1 ]; then
        if [ "$STATUS" = needs_login ]; then STATUS=login_failed; fi
        return 0
    fi
    submit_form
    # The gateway can complete login even when it closes the POST without a reply.
    if verify_online; then STATUS=online; else STATUS=login_failed; fi
}

read_number() {
    case "$1" in ''|*[!0-9]*) printf '%s\n' "$4"; return ;; esac
    number=$1
    case "$number" in
        0*) number=$(printf '%s\n' "$number" | sed 's/^0*//'); number=${number:-0} ;;
    esac
    if [ "${#number}" -le 4 ] && [ "$number" -ge "$2" ] && [ "$number" -le "$3" ]; then
        printf '%s\n' "$number"
    else
        printf '%s\n' "$4"
    fi
}

load_gateway() {
    GATEWAY=
    PINNED_GATEWAY=
    VALID_GATEWAY=1
    configured=$(uci -q get ncut-autologin.main.portal_url) || configured=
    if [ -z "$configured" ]; then
        [ -f "$GATEWAY_FILE" ] || return 0
        cached=$(cat "$GATEWAY_FILE" 2>/dev/null) || return 0
        canonical=$(origin "$cached") || return 0
        if [ "$cached" = "$canonical" ]; then GATEWAY=$canonical; fi
        return 0
    fi
    case "$configured" in
        *\?*|*\#*) VALID_GATEWAY=0; return 0 ;;
    esac
    case "$(url_path "$configured")" in
        /|/login) PINNED_GATEWAY=$(origin "$configured") || VALID_GATEWAY=0 ;;
        *) VALID_GATEWAY=0 ;;
    esac
    GATEWAY=$PINNED_GATEWAY
}

remember_gateway() {
    [ -z "$PINNED_GATEWAY" ] && [ "$1" != "$GATEWAY" ] || return 0
    GATEWAY=$1
    configured=$(uci -q get ncut-autologin.main.portal_url) || configured=
    [ -z "$configured" ] && [ ! -d "$GATEWAY_FILE" ] || return 0
    # Multiple processes can discover a gateway at once. Each publishes a
    # complete file with an atomic rename on the persistent filesystem.
    if [ -f "$GATEWAY_FILE" ] && [ "$(cat "$GATEWAY_FILE" 2>/dev/null)" = "$GATEWAY" ]; then return 0; fi
    gateway_tmp=$(mktemp "$GATEWAY_FILE.XXXXXX" 2>/dev/null) || return 0
    (
        printf '%s\n' "$GATEWAY" > "$gateway_tmp" && sync && mv -f "$gateway_tmp" "$GATEWAY_FILE" && sync
    ) 2>/dev/null || rm -f "$gateway_tmp" 2>/dev/null || :
}

load_settings() {
    load_gateway
    USERNAME=$(uci -q get ncut-autologin.main.username) || USERNAME=
    PASSWORD=$(uci -q get ncut-autologin.main.password) || PASSWORD=
    interval=$(uci -q get ncut-autologin.main.interval) || interval=
    renewal=$(uci -q get ncut-autologin.main.renewal_minutes) || renewal=
    INTERVAL=$(read_number "$interval" 5 3600 15)
    RENEWAL_SECONDS=0
    if [ -n "$PINNED_GATEWAY" ]; then
        RENEWAL_SECONDS=$(($(read_number "$renewal" 0 1440 30) * 60))
    fi
}

uptime_seconds() { cut -d. -f1 /proc/uptime; }

case "${1:-run}" in
    check) load_gateway; probe; printf '%s\n' "$STATUS"; [ "$STATUS" = online ]; exit $? ;;
    login) load_settings; probe; recover; printf '%s\n' "$STATUS"; [ "$STATUS" = online ]; exit $? ;;
    gateway)
        load_gateway
        if [ -n "$GATEWAY" ] && [ -z "$PINNED_GATEWAY" ]; then printf '%s\n' "$GATEWAY"; fi
        exit 0
        ;;
    run) ;;
    *) printf 'Usage: %s [check|login|gateway|run]\n' "$0" >&2; exit 1 ;;
esac

previous=
policy=
deadline=0
delay=15
while :; do
    load_settings
    if [ "$policy" != "$PINNED_GATEWAY|$RENEWAL_SECONDS" ]; then
        policy="$PINNED_GATEWAY|$RENEWAL_SECONDS"
        deadline=$(($(uptime_seconds) + RENEWAL_SECONDS))
    fi
    probe
    if [ "$STATUS" != online ]; then
        recover
        if [ "$STATUS" = online ]; then deadline=$(($(uptime_seconds) + RENEWAL_SECONDS)); fi
    elif [ "$RENEWAL_SECONDS" -gt 0 ] && [ "$(uptime_seconds)" -ge "$deadline" ]; then
        RENEWED=0
        if [ -n "$USERNAME" ] && [ -n "$PASSWORD" ] && direct_form "$PINNED_GATEWAY"; then
            submit_form
            if ! verify_online; then STATUS=login_failed; fi
        fi
        if [ "$RENEWED" = 1 ] && [ "$STATUS" = online ]; then
            log renewed
        elif [ "$STATUS" = online ]; then
            log renewal_unconfirmed
        fi
        deadline=$(($(uptime_seconds) + RENEWAL_SECONDS))
    fi
    if [ "$STATUS" != "$previous" ]; then log "$STATUS"; previous=$STATUS; fi
    if [ "$STATUS" = online ]; then
        delay=$INTERVAL
        if [ "$RENEWAL_SECONDS" -gt 0 ]; then
            remaining=$((deadline - $(uptime_seconds)))
            if [ "$remaining" -lt 1 ]; then remaining=1; fi
            if [ "$remaining" -lt "$delay" ]; then delay=$remaining; fi
        fi
    elif [ "$STATUS" = unstable ]; then
        # No login was sent. Keep checking so a restored link is noticed promptly.
        delay=$INTERVAL
    else
        delay=$((delay * 2))
        if [ "$delay" -lt "$INTERVAL" ]; then delay=$INTERVAL; fi
        if [ "$delay" -gt 300 ]; then delay=300; fi
    fi
    sleep "$delay" &
    SLEEP_PID=$!
    wait "$SLEEP_PID"
    SLEEP_PID=
done
