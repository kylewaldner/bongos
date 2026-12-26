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

    # With a standard error terminal from bongos, each command line runs with
    # fd 2 there, between a start and an end marker on it, after an E mark;
    # the old fd 2 waits in a descriptor zsh picks. Nothing changes without a
    # path or when the terminal cannot be opened.
    __bongos_err_start() {
        [[ -n $__bongos_err_tty && -z ${__bongos_err-} && -w $__bongos_err_tty ]] || return 0
        exec {__bongos_err}>&2 || { unset __bongos_err; return 0; }
        if ! exec 2>"$__bongos_err_tty"; then
            exec {__bongos_err}>&-
            unset __bongos_err
            return 0
        fi
        builtin printf '\033]7417;bongos;%s;S\007' "$__bongos_nonce" >&2
        __bongos_mark E
        return 0
    }

    # Writes the end marker (to the terminal itself: the command may have
    # moved fd 2) and gives fd 2 back before the command end mark.
    __bongos_err_end() {
        if [[ -n ${__bongos_err-} ]]; then
            builtin printf '\033]7417;bongos;%s;F\007' "$__bongos_nonce" 2>/dev/null >"$__bongos_err_tty"
            exec 2>&$__bongos_err {__bongos_err}>&-
            unset __bongos_err
        fi
        return 0
    }

    __bongos_precmd() {
        local exit_status=$?
        __bongos_err_end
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
        __bongos_err_start
    }

    autoload -Uz add-zsh-hook
    add-zsh-hook precmd __bongos_precmd
    add-zsh-hook preexec __bongos_preexec
    # First, so it sees the command's exit status before other hooks run.
    precmd_functions=(__bongos_precmd ${precmd_functions:#__bongos_precmd})
fi
