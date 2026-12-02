#!/usr/bin/env sh
set -eu

BIN_DIR="${HOME}/.local/bin"

echo "==> Building where_? (release, zero external crates)..."
if ! command -v cargo >/dev/null 2>&1; then
  echo "error: cargo/rustc not found. Install Rust via https://rustup.rs or your distro package manager." >&2
  exit 1
fi

cargo build --release

mkdir -p "$BIN_DIR"
install -m 755 target/release/here "$BIN_DIR/here"
ln -sfn "$BIN_DIR/here" "$BIN_DIR/where"

echo "==> Installed:"
echo "    $BIN_DIR/here"
echo "    $BIN_DIR/where -> $BIN_DIR/here"

# Shell integration hints (non-destructive)
SHELL_NAME="$(basename "${SHELL:-sh}")"
case "$SHELL_NAME" in
  zsh)
    ZSHRC="${HOME}/.zshrc"
    if [ -f "$ZSHRC" ] && ! grep -q 'alias where=' "$ZSHRC"; then
      {
        echo ""
        echo "# where_? — fast CLI & TUI file search"
        echo 'if [ -x "$HOME/.local/bin/where" ]; then'
        echo '  alias where="$HOME/.local/bin/where"'
        echo 'fi'
      } >> "$ZSHRC"
      echo "==> Added Zsh alias in $ZSHRC (overrides zsh builtin 'where')."
      echo "    Run: source ~/.zshrc"
    else
      echo "==> Zsh note: ensure 'alias where=\"\$HOME/.local/bin/where\"' is in ~/.zshrc"
    fi
    ;;
  fish)
    echo "==> Fish note: run 'fish_add_path ~/.local/bin'"
    ;;
  *)
    case ":$PATH:" in
      *":$BIN_DIR:"*) ;;
      *) echo "==> Add to your shell rc: export PATH=\"\$HOME/.local/bin:\$PATH\"" ;;
    esac
    ;;
esac

echo "==> Done! Try: where --help   or   where /tui"
