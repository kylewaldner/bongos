# Bongos shell integration for zsh: reads the user's .zlogin. See .zshenv.
#
# Only a login shell that is not interactive gets here: an interactive one has
# the user's ZDOTDIR back after .zshrc, so zsh reads the user's .zlogin itself.

__bongos_use_user_zdotdir
unfunction __bongos_use_user_zdotdir __bongos_keep_user_zdotdir
unset __bongos_zdotdir __bongos_user_zdotdir
if [[ -r ${ZDOTDIR:-$HOME}/.zlogin ]]; then
    source "${ZDOTDIR:-$HOME}/.zlogin"
fi
