echo 6 > n
call=$(../ask run --version . number)
../ask wait "${call%% *}" >&2
echo broken > n
echo "I made it better still."
