#!/usr/bin/env bash
# Installs the Lanvox desktop for the current user (no root): the binary in ~/.local/bin,
# the icon, the .desktop entry and the lanvox:// (and legacy huddle://) link handler.
#
#   cargo build --release && ./scripts/install-linux.sh
#   ./scripts/install-linux.sh --uninstall
#
# Settings, identities and history in ~/.config/Lanvox and ~/.local/share/Lanvox are
# never touched, and neither is the key in the keyring.
set -euo pipefail

app_id="io.github.victorlfdev.Lanvox"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
bin_dir="${XDG_BIN_HOME:-$HOME/.local/bin}"
data_dir="${XDG_DATA_HOME:-$HOME/.local/share}"
binary="$bin_dir/lanvox"
desktop="$data_dir/applications/$app_id.desktop"
icon="$data_dir/icons/hicolor/256x256/apps/$app_id.png"

refresh() {
    command -v update-desktop-database >/dev/null && update-desktop-database -q "$data_dir/applications" || true
    command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t "$data_dir/icons/hicolor" || true
    command -v kbuildsycoca6 >/dev/null && kbuildsycoca6 --noincremental >/dev/null 2>&1 || true
}

if [[ "${1:-}" == "--uninstall" ]]; then
    rm -f "$binary" "$desktop" "$icon"
    autostart="${XDG_CONFIG_HOME:-$HOME/.config}/autostart/$app_id.desktop"
    rm -f "$autostart"
    refresh
    echo "Lanvox removido. Seus dados em ~/.config/Lanvox e ~/.local/share/Lanvox foram mantidos."
    exit 0
fi

source_binary="${1:-$here/target/release/lanvox}"
if [[ ! -x "$source_binary" ]]; then
    echo "Binário não encontrado em $source_binary. Rode 'cargo build --release' em app/." >&2
    exit 1
fi
# The path goes into the Exec line unescaped: refuse characters that would need quoting.
if [[ "$binary" =~ [[:space:]\"\`\$\\%\'\;\&\|\<\>\(\)\*\?\#\~] ]]; then
    echo "O caminho $binary contém caracteres não suportados; defina XDG_BIN_HOME." >&2
    exit 1
fi

install -Dm755 "$source_binary" "$binary"
install -Dm644 "$here/assets/icon.png" "$icon"
install -d "$data_dir/applications"
sed "s|@EXEC@|$binary|" "$here/packaging/linux/$app_id.desktop" > "$desktop.tmp"
chmod 644 "$desktop.tmp"
mv "$desktop.tmp" "$desktop"
refresh
if command -v xdg-mime >/dev/null; then
    # xdg-mime prints harmless helper noise on some desktops; the result is checked below.
    xdg-mime default "$app_id.desktop" x-scheme-handler/lanvox 2>/dev/null || true
    xdg-mime default "$app_id.desktop" x-scheme-handler/huddle 2>/dev/null || true
    if [[ "$(xdg-mime query default x-scheme-handler/lanvox 2>/dev/null)" != "$app_id.desktop" ]]; then
        echo "Aviso: não foi possível registrar os links lanvox:// neste desktop." >&2
    fi
fi

echo "Lanvox instalado em $binary."
case ":$PATH:" in
    *":$bin_dir:"*) ;;
    *) echo "Aviso: $bin_dir não está no PATH; o menu de aplicativos funciona mesmo assim." ;;
esac
