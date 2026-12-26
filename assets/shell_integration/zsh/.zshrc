# Bongos shell integration for zsh: reads the user's .zshrc, then adds the hooks
# that print bongos marks. See .zshenv.
#
# A mark is ESC ] 7417 ; bongos ; <nonce> ; <kind> BEL, with kind A (prompt
# start), B;<cwd base64>;<command base64> (a command line was accepted), C (its
# output starts) and D;<exit status> (it finished). Nothing else changes: no
# prompt, option or history setting.

# From here on ZDOTDIR is the user's, so a zsh started later is not injected.
__bongos_use_user_zdotdir
unfunction __bongos_use_user_zdotdir __bongos_keep_user_zdotdir
unset __bongos_zdotdir __bongos_user_zdotdir
if [[ -r ${ZDOTDIR:-$HOME}/.zshrc ]]; then
    source "${ZDOTDIR:-$HOME}/.zshrc"
fi

if [[ -n $__bongos_nonce ]] && (( ! ${+__bongos_running} )); then
    # 1 while a command line runs (between its B and D marks).
    typeset -g __bongos_running=0

    __bongos_mark() {
        builtin printf '\033]7417;bongos;%s;%s\007' "$__bongos_nonce" "$1"
    }

    __bongos_base64() {
        builtin printf '%s' "$1" | command base64 | command tr -d '\n'
    }

    __bongos_precmd() {
        local exit_status=$?
        if (( __bongos_running )); then
            __bongos_running=0
            __bongos_mark "D;$exit_status"
        fi
        __bongos_mark A
        return $exit_status
    }

    __bongos_preexec() {
        __bongos_running=1
        __bongos_mark "B;$(__bongos_base64 "$PWD");$(__bongos_base64 "${1:-$3}")"
        __bongos_mark C
    }

    autoload -Uz add-zsh-hook
    add-zsh-hook precmd __bongos_precmd
    add-zsh-hook preexec __bongos_preexec
    # First, so it sees the command's exit status before other hooks run.
    precmd_functions=(__bongos_precmd ${precmd_functions:#__bongos_precmd})
fi
