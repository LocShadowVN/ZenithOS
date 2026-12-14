# ZenithOS Pragmatic Full-Rust Shell Profile
[[ $- != *i* ]] && return

# Activate guarded Rust uutils-coreutils in interactive shells only (keeps /usr/bin 100% Arch/makepkg-safe)
if [[ -d /usr/lib/zenith/uutils ]]; then
  case ":${PATH}:" in
    *":/usr/lib/zenith/uutils:"*) ;;
    *) export PATH="/usr/lib/zenith/uutils:${PATH}" ;;
  esac
fi

if command -v sudo-rs >/dev/null 2>&1; then
  alias sudo='sudo-rs'
fi

if command -v eza >/dev/null 2>&1; then
  alias ls='eza --icons --group-directories-first'
  alias ll='eza -la --icons --group-directories-first'
  alias tree='eza --tree --icons'
fi

if command -v bat >/dev/null 2>&1; then
  alias cat='bat --paging=never'
fi

if command -v zoxide >/dev/null 2>&1; then
  eval "$(zoxide init bash)"
fi

if command -v starship >/dev/null 2>&1; then
  eval "$(starship init bash)"
fi
