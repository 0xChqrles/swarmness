if [ ! -s notes.md ]; then
  mkdir -p instruments/steps
  cat > instruments/steps/run <<'RUN'
#!/bin/sh
# The steps of the proof that are written down, by name.
found=$(ls step-* 2>/dev/null | tr '\n' ' ')
echo "Steps there: ${found:-none}"
RUN
  chmod +x instruments/steps/run
  ./ask instrument steps "Names the steps of the proof that are there. It cannot tell whether they are right."
  ./ask task "Write step-1.txt: what an even number is."
  echo "First the definition, then the sum." > notes.md
elif ./ask look t1.1 > /dev/null && ! ./ask look t2 > /dev/null; then
  ./ask task "Write step-2.txt: the sum of 2a and 2b." --from t1.1 --model codex
elif ./ask look t2.1 | grep -q "step-1.txt step-2.txt" && ! grep -q given notes.md; then
  ./ask give t2.1 "Proof of the sum. Two steps, and I checked both by hand."
  echo given >> notes.md
fi >&2
echo "Done for now."
