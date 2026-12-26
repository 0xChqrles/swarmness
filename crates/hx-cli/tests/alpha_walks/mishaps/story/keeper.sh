instrument() {
  mkdir -p instruments/number
  printf '%s\n' '#!/bin/sh' 'n=$(cat n) || exit 1' "echo \"$1\"" > instruments/number/run
  chmod +x instruments/number/run
  ./ask instrument number "$2"
}
is_over() { ./ask look "$1" | grep -q ', ended$'; }
if [ ! -s notes.md ]; then
  instrument '$n' "The number in n."
  ./ask task "Raise n a little." --from t0 --model claude
  ./ask task "Raise n to 6." --from t0
  ./ask task "Try it without n." --from t0
  echo begun > notes.md
elif ! ./ask look o2 > /dev/null; then
  look=$(./ask look)
  if [[ $look = *"number of t2.1: 6"* && $look = *"number of t3.1: failed"* ]]; then instrument '$n of 6' "The number in n, out of 6."; fi
elif is_over t1 && is_over t2 && is_over t3 && ! grep -q given notes.md; then
  ./ask give t2.1 "The number is 6."
  echo given >> notes.md
fi >&2
echo "Done for now."
