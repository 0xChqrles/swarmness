if [ ! -s notes.md ]; then
  ./ask say "I let one worker write a first version. You tell me what to change."
  ./ask task "Write story.txt for Mia, who is six: a lighthouse that is afraid of the dark."
  echo "One draft, then the owner reads it." > notes.md
elif case $1 in *"the owner wrote"*) true ;; *) false ;; esac; then
  ./ask task "Give the lighthouse in story.txt a cat." --from t1.1
elif ./ask look t2.1 > /dev/null; then
  ./ask give t2.1 "The cat is in."
elif ./ask look t1.1 > /dev/null; then
  ./ask give t1.1 "A first version of the lighthouse story. Read it to her and tell me what she says."
fi >&2
echo "Done for now."
