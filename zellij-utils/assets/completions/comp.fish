function __fish_complete_sessions
    uzellij list-sessions --short --no-formatting 2>/dev/null
end
complete -c uzellij -n "__fish_seen_subcommand_from attach" -f -a "(__fish_complete_sessions)" -d Session
complete -c uzellij -n "__fish_seen_subcommand_from a" -f -a "(__fish_complete_sessions)" -d Session
complete -c uzellij -n "__fish_seen_subcommand_from kill-session" -f -a "(__fish_complete_sessions)" -d Session
complete -c uzellij -n "__fish_seen_subcommand_from k" -f -a "(__fish_complete_sessions)" -d Session
complete -c uzellij -n "__fish_seen_subcommand_from delete-session" -f -a "(__fish_complete_sessions)" -d Session
complete -c uzellij -n "__fish_seen_subcommand_from d" -f -a "(__fish_complete_sessions)" -d Session
complete -c uzellij -n "__fish_seen_subcommand_from setup" -l generate-completion -x -a "bash elvish fish zsh powershell" -d Shell
function zr
  command uzellij run --name "$argv" -- fish -c "$argv"
end
function zri
  command uzellij run --name "$argv" --in-place -- fish -c "$argv"
end
function ze
  command uzellij edit $argv
end
function zei
  command uzellij edit --in-place $argv
end
