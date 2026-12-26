# The first session has a tool refused and runs into the limit of its account.
if [ ! -f begun ]; then
  touch begun
  until=$(($(date +%s) + 7200))
  echo '{"type":"system","subtype":"api_retry","error":"rate_limit","usage_limit":{"resets_at":'$until',"rate_limit_type":"seven_day"}}' >&3
  echo '{"type":"result","subtype":"success","is_error":true,"result":"You have hit your weekly limit","permission_denials":[{"tool_name":"Bash","tool_input":{"command":"ls"}}]}' >&3
  exit 1
fi
# The second one works until the keeper has put another instrument in use.
until ../ask look o2 > /dev/null; do sleep 0.2; done
echo 5 > n
../ask run --version . number >&2
echo "It is 5."
