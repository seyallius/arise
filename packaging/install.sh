#!/bin/sh
set -eu

usage() {
    echo "Usage: sudo $0 ARTIFACT_DIR" >&2
    echo "ARTIFACT_DIR must contain arised, arise.service, and arise.toml.sample." >&2
    exit 2
}

[ "$#" -eq 1 ] || usage
[ "$(id -u)" -eq 0 ] || { echo "Run explicitly with sudo/root; this changes system files." >&2; exit 1; }
[ "$(uname -m)" = x86_64 ] || { echo "Only Ubuntu/Debian x86_64 is supported." >&2; exit 1; }

artifact=$(CDPATH= cd -- "$1" && pwd)
for file in arised arise.service arise.toml.sample; do
    [ -f "$artifact/$file" ] || { echo "Missing artifact: $file" >&2; exit 1; }
done
[ -x "$artifact/arised" ] || { echo "arised must be executable." >&2; exit 1; }

was_active=0
service_state=$(systemctl show --property=ActiveState --value arise.service) || {
    echo "Could not determine arise.service state; installation aborted." >&2
    exit 1
}
case "$service_state" in
    active) was_active=1 ;;
    inactive|failed|activating|deactivating|maintenance|reloading|refreshing|unknown|'')
        ;;
    *)
        echo "Unexpected arise.service state; installation aborted." >&2
        exit 1
        ;;
esac

if ! getent passwd arise >/dev/null; then
    useradd --system --no-create-home --shell /usr/sbin/nologin arise
fi
install -d -o root -g arise -m 0750 /etc/arise
[ -e /etc/arise/arise.toml ] || install -o root -g arise -m 0640 "$artifact/arise.toml.sample" /etc/arise/arise.toml
install -o root -g root -m 0755 "$artifact/arised" /usr/local/bin/arised
install -o root -g root -m 0644 "$artifact/arise.service" /etc/systemd/system/arise.service
systemctl daemon-reload
if [ "$was_active" -eq 1 ]; then
    systemctl restart arise.service
fi

cat <<'EOF'
Installed/updated the binary and service. An already-active service was restarted; an inactive
service remains inactive. Existing config, token, and sudoers were left untouched.
Before starting for the first time:
  1. Create a Telegram bot with @BotFather.
  2. Create /etc/arise/telegram_bot_token as root:root mode 0600 and enter the token with sudoedit.
  3. While arise.service is stopped, message the bot privately; use Telegram getUpdates to find
     message.from.id and message.chat.id (see README.md). Set those IDs and host_label in
     /etc/arise/arise.toml using sudoedit.
  4. Check the config. Actions stay disabled unless you explicitly configure them. This installer
     does not create sudoers grants or enable/start the service.
If you already maintain /etc/sudoers.d/arise, this installer leaves it alone.
Then: systemctl enable --now arise.service
EOF
