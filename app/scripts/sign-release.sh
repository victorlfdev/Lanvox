#!/usr/bin/env bash
# Signs the update manifest of a DRAFT release and attaches it, as sign-release.ps1 does.
# Runs on the maintainer's machine: the private key never goes to GitHub.
#
#   ./scripts/sign-release.sh --version 0.1.1 --key /private/lanvox-update.key --notes "O que mudou"
#
# LANVOX_UPDATE_KEY can replace --key, --repo owner/name selects another repository, and
# --publish also publishes the draft. Needs gh, jq, openssl and cargo.
set -euo pipefail

fail() {
    echo "Erro: $*" >&2
    exit 1
}

version="" notes="" key="${LANVOX_UPDATE_KEY:-}" repo=() publish=false
while (($#)); do
    case "$1" in
        --version | --notes | --key | --repo)
            (($# >= 2)) || fail "falta o valor de $1."
            case "$1" in
                --version) version="$2" ;;
                --notes) notes="$2" ;;
                --key) key="$2" ;;
                --repo) repo=(--repo "$2") ;;
            esac
            shift 2
            ;;
        --publish)
            publish=true
            shift
            ;;
        -h | --help)
            sed -n '2,8s/^# \{0,1\}//p' "${BASH_SOURCE[0]}"
            exit 0
            ;;
        *) fail "opção desconhecida: $1" ;;
    esac
done

[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "informe --version x.y.z, só números (ex.: 0.1.1)."
[[ -n "$key" ]] || fail "informe --key ou defina LANVOX_UPDATE_KEY com o caminho da chave privada."
[[ -f "$key" ]] || fail "chave privada não encontrada: $key"
[[ "$notes" != --* ]] || fail "as notas não podem começar com --."
for tool in gh jq openssl cargo; do
    command -v "$tool" >/dev/null || fail "$tool não encontrado."
done
key="$(realpath -- "$key")"

cd "$(dirname "${BASH_SOURCE[0]}")/.."
tag="v$version"

# The version in Cargo.toml must match the tag, as in the release workflow.
cargo_version="$(sed -nE 's/^version *= *"([^"]+)".*/\1/p' Cargo.toml | head -n 1)"
[[ "$cargo_version" == "$version" ]] || fail "Cargo.toml está em $cargo_version, mas você pediu $version."
public_key="$(sed -nE 's/^pub const PUBLIC_KEY_HEX: &str = "([0-9a-f]{64})";.*/\1/p' src/updater.rs)"
[[ -n "$public_key" ]] || fail "PUBLIC_KEY_HEX não encontrada em src/updater.rs."

# The draft must exist, still be unpublished and have no manifest.
release="$(gh release view "$tag" "${repo[@]}" --json isDraft,assets)" ||
    fail "release $tag não encontrada. O workflow de release já terminou?"
jq -e '.isDraft' <<<"$release" >/dev/null ||
    fail "a release $tag já foi publicada; não reassine nem republique um número lançado."
if jq -e 'any(.assets[]; .name | startswith("update-manifest.json"))' <<<"$release" >/dev/null; then
    fail "a release $tag já tem manifesto anexado. Remova-o no GitHub antes de assinar de novo."
fi

work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT

echo "Baixando o instalador de $tag..."
gh release download "$tag" "${repo[@]}" --pattern '*-setup.exe' --dir "$work/download"
installers=("$work"/download/*-setup.exe)
if ((${#installers[@]} != 1)) || [[ ! -f "${installers[0]}" ]]; then
    fail "a release precisa ter exatamente um instalador."
fi
installer="${installers[0]}"
echo "Instalador: $(basename "$installer") ($(du -h --apparent-size "$installer" | cut -f1))"

echo "Assinando o manifesto..."
signed="$work/signed"
cargo run --locked --release -- --update-sign "$installer" --update-key "$key" \
    --update-version "$version" --update-notes "$notes" --out "$signed"
manifest="$signed/update-manifest.json"
signature="$manifest.sig"
[[ -s "$manifest" && -s "$signature" ]] || fail "manifesto ou assinatura não foi gerado."

# Installed apps accept only the key compiled into them, so another one must stop here.
# The DER prefix turns the raw Ed25519 key into one that openssl reads.
unhex() { printf '%b' "$(sed 's/../\\x&/g' <<<"$1")"; }
unhex "302a300506032b6570032100$public_key" >"$work/public.der"
unhex "$(<"$signature")" >"$work/signature.bin"
{ printf 'lanvox-update-v1\n' && cat "$manifest"; } >"$work/message"
openssl pkeyutl -verify -pubin -keyform DER -inkey "$work/public.der" -rawin \
    -in "$work/message" -sigfile "$work/signature.bin" >/dev/null 2>&1 ||
    fail "a assinatura não corresponde a PUBLIC_KEY_HEX. É a chave certa? Nada foi anexado."
echo "Assinatura conferida com a chave pública do app."

echo "Anexando manifesto e assinatura ao rascunho..."
gh release upload "$tag" "$manifest" "$signature" "${repo[@]}"

if $publish; then
    echo "Publicando $tag..."
    gh release edit "$tag" --draft=false "${repo[@]}"
    echo "Release $tag publicada."
else
    echo "Pronto. Revise o rascunho no GitHub e publique, ou use --publish na próxima vez."
fi
