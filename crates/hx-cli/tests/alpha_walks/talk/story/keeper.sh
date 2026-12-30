case $1 in
  *"that is not started yet"*)
    # One session for the whole talk. What it is told decides what it says and how the goal changes.
    {
      ./ask task "Write it at once." > refused || true
      printf '# A card for Ana\n\nStill open: what is on it.\n' > goal.md
      ./ask say "What does she like?"
      while words=$(./ask wait owner); do
        case $words in
          *boats*)
            printf '# A card for Ana\n\nThree lines about boats.\n' > goal.md
            ./ask say "Boats it is, in three lines." ;;
          *"go on"*) ./ask say "Type /start, and the work begins." ;;
          *) break ;;
        esac
      done
    } >&2 ;;
  *"Three lines about boats."*"you: What does she like?"*)
    if ./ask look t1.1 > /dev/null; then
      ./ask give t1.1 "The card is there."
    else
      ./ask task "Write card.txt: three lines about boats, signed as in name.txt."
    fi >&2 ;;
esac
echo "Done for now."
