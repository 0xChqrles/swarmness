# File 3 is the raw stream: what the tool says about each step.
does() {
  echo '{"type":"assistant","message":{"id":"m'$1'","usage":{"input_tokens":600},"content":[{"type":"tool_use","id":"'$1'","name":"'$2'","input":'"$3"'}]}}' >&3
  echo '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"'$1'","content":"'"$4"'"}]}}' >&3
}
case $1 in
  *"It has to rhyme."*) ./ask say "It rhymes now." >&2 ;;
  # It thinks for longer than the owner waits.
  *)
    does 1 Bash '{"command":"ls"}' sea.txt
    does 2 Edit '{"file_path":"sea.txt","old_string":"grey","new_string":"blue"}' ""
    sleep 60 ;;
esac
echo "Done for now."
