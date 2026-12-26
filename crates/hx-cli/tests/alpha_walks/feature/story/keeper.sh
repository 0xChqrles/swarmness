# It looks before it acts: an earlier session may have been cut off.
has() { ./ask look "$1" > /dev/null; }
is_over() { ./ask look "$1" | grep -q ', ended$'; }
{
if ! has o1; then
  mkdir -p instruments/checks
  cat > instruments/checks/run <<'RUN'
#!/bin/sh
# One point for each check that holds.
n=0
out=$(sh ./export.sh 2>/dev/null)
case $out in *apple,3*) n=$((n + 1)) ;; esac
case $out in name,count*) n=$((n + 1)) ;; esac
echo "$n of 2 checks pass."
RUN
  chmod +x instruments/checks/run
  ./ask instrument checks "Counts the checks that pass: the orders are in the file, and it has a header."
  ./ask say "I give the export and its header to two workers. Do you want a comma between the fields?"
fi
has t1 || ./ask task "Write export.sh: it prints every order as name,count." --from t0
has t2 || ./ask task "Write header.sh: it prints the header of the csv file." --from t0
if ! has t3 && is_over t1 && is_over t2; then
  ./ask task "Put the header of hx/t2.1 in front of the export, and measure it." --from hx/t1.1
elif has t3.1 && ./ask look t3.1 | grep -q "2 of 2" && ! grep -q given notes.md; then
  ./ask give t3.1 "The csv export is there: run export.sh. Both checks pass."
  echo "t3.1 is given." >> notes.md
fi
} >&2
echo "Notes are up to date."
