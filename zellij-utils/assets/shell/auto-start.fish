# The following snippet is meant to be used like this in your fish config:
#
# if status is-interactive
#     # Configure auto-attach/exit to your likings (default is off).
#     # set UZELLIJ_AUTO_ATTACH true
#     # set UZELLIJ_AUTO_EXIT true
#     eval (uzellij setup --generate-auto-start fish | string collect)
# end
# Only in interactive shells with a terminal.
if not set -q UZELLIJ; and status is-interactive; and isatty stdin
    if test "$UZELLIJ_AUTO_ATTACH" = "true"
        uzellij attach -c
    else
        uzellij
    end

    if test "$UZELLIJ_AUTO_EXIT" = "true"
        kill $fish_pid
    end
end
