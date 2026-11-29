# Only in interactive shells with a terminal, not running a -c command.
if [[ -z "$UZELLIJ" && $- == *i* && -z "$BASH_EXECUTION_STRING" && -t 0 ]]; then
    if [[ "$UZELLIJ_AUTO_ATTACH" == "true" ]]; then
        uzellij attach -c
    else
        uzellij
    fi

    if [[ "$UZELLIJ_AUTO_EXIT" == "true" ]]; then
        exit
    fi
fi
