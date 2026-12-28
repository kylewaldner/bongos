# Bongos shell integration for zsh: reads the user's .zprofile. See .zshenv.

__bongos_use_user_zdotdir
if [[ -r ${ZDOTDIR:-$HOME}/.zprofile ]]; then
    source "${ZDOTDIR:-$HOME}/.zprofile"
fi
__bongos_keep_user_zdotdir
# zsh reads .zshrc or .zlogin from here.
typeset -g ZDOTDIR=$__bongos_zdotdir
