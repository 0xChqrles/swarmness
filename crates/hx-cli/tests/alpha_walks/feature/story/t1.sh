printf '#!/bin/sh\nsh ./orders.sh | tr " " ","\n' > export.sh
../ask measure >&2
sleep 1
echo "The export is written."
