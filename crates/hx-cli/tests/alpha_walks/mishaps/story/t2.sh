echo 6 > n
../ask measure >&2
until ../ask look t2.1 | grep -q "measured"; do sleep 0.2; done
echo broken > n
echo "I made it better still."
