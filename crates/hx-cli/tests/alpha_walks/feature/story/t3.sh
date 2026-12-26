git checkout -q hx/t2.1 -- header.sh
printf '#!/bin/sh\nsh ./header.sh\nsh ./orders.sh | tr " " ","\n' > export.sh
call=$(../ask run --version . checks)
../ask wait "${call%% *}" >&2
echo "Header and orders are in one file."
