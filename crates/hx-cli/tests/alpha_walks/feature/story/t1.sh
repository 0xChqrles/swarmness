printf '#!/bin/sh\nsh ./orders.sh | tr " " ","\n' > export.sh
../ask run --version . checks >&2
sleep 1
echo "The export is written."
