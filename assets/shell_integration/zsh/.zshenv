# Bongos shell integration for zsh.
#
# Bongos starts zsh with ZDOTDIR pointing at this directory, so zsh reads these
# files in place of the user's. Each one restores the user's ZDOTDIR (passed in
# BONGOS_USER_ZDOTDIR; unset means the user had none, so HOME) and sources the
# user's file of the same name. Before the user's .zshrc runs, ZDOTDIR is the
# user's again for good, so a zsh started from there on is not injected. The
# .zshrc here then adds precmd and preexec hooks that print bongos marks.

# The nonce moves into an unexported parameter and the environment variable is
# unset, so children, nested shells, tmux and ssh sessions do not inherit it.
# This is no defense against a process of the same user reading this shell's
# own initial environment (/proc/<pid>/environ), which still holds it.
typeset -g __bongos_nonce=${BONGOS_TERM_NONCE-}
unset BONGOS_TERM_NONCE
# The standard error terminal's path, when bongos gives one (see .zshrc).
typeset -g __bongos_err_tty=${BONGOS_TERM_ERR_TTY-}
unset BONGOS_TERM_ERR_TTY
typeset -g __bongos_zdotdir=$ZDOTDIR
if (( ${+BONGOS_USER_ZDOTDIR} )); then
    typeset -g __bongos_user_zdotdir=$BONGOS_USER_ZDOTDIR
    unset BONGOS_USER_ZDOTDIR
fi

# Sets ZDOTDIR to the user's, or unsets it when the user had none.
__bongos_use_user_zdotdir() {
    if (( ${+__bongos_user_zdotdir} )); then
        typeset -g ZDOTDIR=$__bongos_user_zdotdir
    else
        unset ZDOTDIR
    fi
}

# Remembers ZDOTDIR as the user's, since the user's file may have changed it.
__bongos_keep_user_zdotdir() {
    if (( ${+ZDOTDIR} )); then
        typeset -g __bongos_user_zdotdir=$ZDOTDIR
    else
        unset __bongos_user_zdotdir
    fi
}

__bongos_use_user_zdotdir
if [[ -r ${ZDOTDIR:-$HOME}/.zshenv ]]; then
    source "${ZDOTDIR:-$HOME}/.zshenv"
fi
__bongos_keep_user_zdotdir
if [[ -o interactive || -o login ]]; then
    # zsh reads the next file from here.
    typeset -g ZDOTDIR=$__bongos_zdotdir
else
    unfunction __bongos_use_user_zdotdir __bongos_keep_user_zdotdir
    unset __bongos_zdotdir __bongos_user_zdotdir
fi
