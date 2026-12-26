# Bongos shell integration for fish.
#
# Bongos starts fish with `--init-command 'source <this file>'`, which runs after
# the user's config. It adds event handlers that print bongos marks:
#
#   ESC ] 7417 ; bongos ; <nonce> ; <kind> BEL
#
# with kind A (prompt start), B;<cwd base64>;<command base64> (a command line
# was accepted), C (its output starts) and D;<exit status> (it finished).
# Nothing else changes: no prompt, option or history setting.

# The nonce moves into an unexported variable and the environment variable is
# erased, so children, nested shells, tmux and ssh sessions started from here
# on do not inherit it. Two limits: this is no defense against a process of the
# same user reading this shell's own initial environment (/proc/<pid>/environ),
# which still holds it; and since --init-command runs after conf.d and
# config.fish, the nonce is still exported while they run, so a program they
# start (an `exec tmux` autostart, say) inherits it.
set -g -u __bongos_nonce $BONGOS_TERM_NONCE
set -e BONGOS_TERM_NONCE

if test -n "$__bongos_nonce"; and not set -q __bongos_running
    # 1 while a command line runs (between its B and D marks).
    set -g __bongos_running 0

    function __bongos_mark
        printf '\x1b]7417;bongos;%s;%s\x07' $__bongos_nonce $argv[1]
    end

    function __bongos_base64
        printf '%s' $argv[1] | command base64 | command tr -d '\n'
    end

    function __bongos_prompt --on-event fish_prompt
        __bongos_mark A
    end

    function __bongos_preexec --on-event fish_preexec
        set -g __bongos_running 1
        set -l directory (__bongos_base64 $PWD)
        set -l command (__bongos_base64 $argv[1])
        __bongos_mark "B;$directory;$command"
        __bongos_mark C
    end

    function __bongos_postexec --on-event fish_postexec
        set -l exit_status $status
        if test "$__bongos_running" = 1
            set -g __bongos_running 0
            __bongos_mark "D;$exit_status"
        end
    end
end
