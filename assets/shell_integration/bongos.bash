# Bongos shell integration for bash.
#
# Bongos starts an interactive bash as `bash --rcfile <this file> -i`. Bash has
# already read its system bashrc (when it was built with one, as on Debian);
# this file reads the user's startup files the way bash would have, then adds
# hooks that print bongos marks:
#
#   ESC ] 7417 ; bongos ; <nonce> ; <kind> BEL
#
# with kind A (prompt start), B;<cwd base64>;<command base64> (a command line
# was accepted), C (its output starts), E (its standard error is on the
# standard error terminal) and D;<exit status> (it finished). The
# hooks chain any PROMPT_COMMAND and DEBUG trap the user already has. Nothing
# else changes: no prompt, option or history setting.

# The nonce moves into an unexported variable and the environment variable is
# unset, so children, nested shells, tmux and ssh sessions do not inherit it.
# This is no defense against a process of the same user reading this shell's
# own initial environment (/proc/<pid>/environ), which still holds it.
__bongos_nonce=${BONGOS_TERM_NONCE-}
unset BONGOS_TERM_NONCE
export -n __bongos_nonce

# When bongos gives the terminal a second terminal for standard error, its path
# comes in BONGOS_TERM_ERR_TTY, and each command line runs with fd 2 there.
# Saving fd 2 in a descriptor bash picks (`exec {fd}>&2`) needs bash 4.1; an
# older bash leaves fd 2 alone.
__bongos_err_tty=${BONGOS_TERM_ERR_TTY-}
unset BONGOS_TERM_ERR_TTY
export -n __bongos_err_tty
if ! (( BASH_VERSINFO[0] > 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 1) )); then
    __bongos_err_tty=
fi

if [ -n "${BONGOS_SHELL_LOGIN-}" ]; then
    # The configured shell asked for a login shell: read the profile files.
    # Bash itself still runs as a non-login shell (--rcfile needs one), so
    # `logout` does not work, ~/.bash_logout is not read on exit and
    # `shopt login_shell` is off.
    unset BONGOS_SHELL_LOGIN
    if [ -r /etc/profile ]; then
        . /etc/profile
    fi
    if [ -r ~/.bash_profile ]; then
        . ~/.bash_profile
    elif [ -r ~/.bash_login ]; then
        . ~/.bash_login
    elif [ -r ~/.profile ]; then
        . ~/.profile
    fi
else
    if [ -r ~/.bashrc ]; then
        . ~/.bashrc
    fi
fi

if [ -n "$__bongos_nonce" ] && [ -z "${__bongos_installed-}" ]; then
    __bongos_installed=1
    # Set while a command line runs (between its B and D marks).
    __bongos_running=
    # Set once the prompt is shown, cleared by the first DEBUG trap of the
    # next command line, so the B mark is printed once per line.
    __bongos_ready=
    __bongos_last_arg=
    __bongos_history_number=

    __bongos_mark() {
        builtin printf '\033]7417;bongos;%s;%s\007' "$__bongos_nonce" "$1"
    }

    __bongos_base64() {
        builtin printf '%s' "$1" | command base64 | command tr -d '\n'
    }

    # Sets $? to $1 and $_ to $2.
    __bongos_restore() {
        return "$1"
    }

    # Points fd 2 at the standard error terminal, keeping the old fd 2 in a
    # descriptor bash picks, writes the start marker there and prints the E
    # mark. Does nothing without a path, and leaves fd 2 as it was (with no
    # marker and no mark) when the terminal cannot be opened. Bongos gives the
    # command the standard error between the start and end markers, so it does
    # not depend on when it reads either terminal.
    __bongos_err_start() {
        if [ -z "$__bongos_err_tty" ] || [ -n "${__bongos_err-}" ]; then
            return 0
        fi
        if [ ! -w "$__bongos_err_tty" ]; then
            return 0
        fi
        exec {__bongos_err}>&2 || { __bongos_err=; return 0; }
        if ! exec 2>"$__bongos_err_tty"; then
            exec {__bongos_err}>&-
            __bongos_err=
            return 0
        fi
        builtin printf '\033]7417;bongos;%s;S\007' "$__bongos_nonce" >&2
        __bongos_mark E
        return 0
    }

    # Writes the end marker (to the terminal itself: the command may have
    # moved fd 2) and gives fd 2 back before the command end mark, so the
    # prompt and anything after the mark write to the main terminal again.
    __bongos_err_end() {
        if [ -n "${__bongos_err-}" ]; then
            builtin printf '\033]7417;bongos;%s;F\007' "$__bongos_nonce" 2>/dev/null >"$__bongos_err_tty"
            exec 2>&$__bongos_err {__bongos_err}>&-
            __bongos_err=
        fi
        return 0
    }

    # The first entry of PROMPT_COMMAND: ends the command line that ran.
    __bongos_precmd() {
        local exit_status=$?
        __bongos_err_end
        if [ -n "$__bongos_running" ]; then
            __bongos_running=
            __bongos_mark "D;$exit_status"
        fi
        __bongos_ready=
        __bongos_restore "$exit_status" "$__bongos_last_arg"
    }

    # The last entry of PROMPT_COMMAND: the prompt is about to be shown.
    __bongos_prompt_ready() {
        local exit_status=$?
        __bongos_mark A
        __bongos_ready=1
        __bongos_restore "$exit_status" "$__bongos_last_arg"
    }

    # Runs from the DEBUG trap before each simple command. $1 is set when the
    # user's DEBUG trap runs after this one; $2 is the $_ the command would see.
    __bongos_debug() {
        local exit_status=$? last_arg=$2
        if [[ ${FUNCNAME[1]-} == __bongos_* ]]; then
            # Functions inherit the DEBUG trap under `set -T` or
            # `shopt -s extdebug`, so it also fires inside these hooks; those
            # commands are not the user's and must not move any mark.
            :
        elif [ "$BASH_COMMAND" = __bongos_precmd ]; then
            __bongos_last_arg=$last_arg
            __bongos_ready=
        elif [ -n "$__bongos_ready" ] && [ -z "${COMP_LINE-}" ]; then
            __bongos_ready=
            __bongos_preexec
        fi
        if [ -n "$1" ]; then
            # The user's trap sees the command's $? and $_, and its own status
            # is the trap's.
            __bongos_restore "$exit_status" "$last_arg"
        else
            # Bash restores $? after the trap itself. Under `shopt -s extdebug`
            # a nonzero trap status skips the command, so the trap ends with 0.
            __bongos_restore 0 "$last_arg"
        fi
    }

    __bongos_preexec() {
        local line command=$BASH_COMMAND
        line=$(HISTTIMEFORMAT= builtin history 1)
        if [[ $line =~ ^\ *([0-9]+)\*?\ +(.*)$ ]]; then
            # The whole line when history saved it; the current simple command
            # when it did not (ignorespace, history off).
            if [ "${BASH_REMATCH[1]}" != "$__bongos_history_number" ] ||
                [[ ${BASH_REMATCH[2]} == *"$BASH_COMMAND"* ]]; then
                command=${BASH_REMATCH[2]}
            fi
            __bongos_history_number=${BASH_REMATCH[1]}
        fi
        __bongos_running=1
        __bongos_mark "B;$(__bongos_base64 "$PWD");$(__bongos_base64 "$command")"
        __bongos_mark C
        __bongos_err_start
    }

    # The user's DEBUG trap runs after ours, in the same trap. This runs at the
    # top level: inside a function, `trap -p DEBUG` shows no trap.
    __bongos_trap_command() {
        __bongos_user_trap=${3-}
    }
    __bongos_user_trap=
    eval "__bongos_trap_command $(builtin trap -p DEBUG)"
    if [ -n "$__bongos_user_trap" ]; then
        builtin trap "__bongos_debug 1 \"\$_\"
$__bongos_user_trap" DEBUG
    else
        builtin trap '__bongos_debug "" "$_"' DEBUG
    fi
    unset -f __bongos_trap_command
    unset __bongos_user_trap

    if [[ "$(declare -p PROMPT_COMMAND 2>/dev/null)" == "declare -a"* ]]; then
        PROMPT_COMMAND=(__bongos_precmd "${PROMPT_COMMAND[@]}" __bongos_prompt_ready)
    else
        PROMPT_COMMAND="__bongos_precmd${PROMPT_COMMAND:+
$PROMPT_COMMAND}
__bongos_prompt_ready"
    fi
fi
