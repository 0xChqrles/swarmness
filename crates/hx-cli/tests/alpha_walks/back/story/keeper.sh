case $1 in
  *"It has to rhyme."*) ./ask say "It rhymes now." >&2 ;;
  # It thinks for longer than the owner waits.
  *) sleep 60 ;;
esac
echo "Done for now."
