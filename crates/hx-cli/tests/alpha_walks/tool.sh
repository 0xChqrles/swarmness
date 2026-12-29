#!/bin/bash
# Stands in for `claude`, `codex` and `agy`: no model, no network, no sign-in. It answers what hx
# asks a tool about itself. A session plays `story/<keeper or task>.sh` in its folder, with the
# prompt as $1; what the script prints are the last words of the session. File 3 is the raw stream.
set -eu
tool=${0##*/}
story=${0%/*}/story
case $tool in
  claude) own=${CLAUDE_CONFIG_DIR:-$HOME/.stub-claude} ;;
  codex) own=${CODEX_HOME:-$HOME/.stub-codex} ;;
  agy) own=$HOME ;;
esac

case "$*" in
  --version) echo "9.9.9 (stub)"; exit ;;
  login | "login --device-auth" | "auth login") echo "This is where $tool asks you to sign in."; sleep 1; touch "$own/signed-in"; exit ;;
  logout | "auth logout") rm "$own/signed-in"; exit ;;
  "auth status --json")
    # It names nobody for the sign-in of this computer.
    if [ -n "${CLAUDE_CONFIG_DIR:-}" ]; then echo '{"email":"me@work.example","orgId":"o-1"}'; fi
    test -f "$own/signed-in"; exit ;;
  "login status" | "login --status") test -f "$own/signed-in"; exit ;;
  "-p /usage "*)
    echo '{"type":"system","usage_report":{"rate_limits":{"limits":[{"kind":"week","percent":20,"resets_at":"2099-01-01T00:00:00Z","scope":null}],"extra_usage":{"is_enabled":false}}}}'
    exit ;;
  app-server*)
    while read -r line; do
      case $line in
        *'"initialize"'*) echo '{"id":0,"result":{}}' ;;
        *rateLimits/read*) echo '{"id":1,"result":{"rateLimits":[{"window":"week","usedPercent":30,"windowDurationMins":10080}]}}'; exit ;;
      esac
    done
    exit ;;
  "-p --input-format stream-json "*)
    read -r line
    echo '{"type":"control_response","response":{"response":{"models":[{"value":"default"},{"value":"big","displayName":"Big 5","supportedEffortLevels":["low","high"]}]}}}'
    exit ;;
  "usage --json")
    echo '{"command":{"data":{"groups":[{"id":"gemini_pool","buckets":[{"id":"gemini_week","window":"week","remaining_fraction":0.9}]}]}}}'
    exit ;;
esac

# The prompt comes after -p, or last.
prompt=${!#}
if [ "$1" = -p ]; then prompt=$2; fi
part=${PWD##*/}
if [ "$part" = project ]; then part=${PWD%/project} part=${part##*/}; fi

exec 3>&1
code=0
said=$(/bin/bash -eu "$story/$part.sh" "$prompt") || code=$?
if [ $code != 0 ]; then exit $code; fi
case $tool in
  claude)
    echo '{"type":"assistant","message":{"content":[{"type":"text","text":"'"$said"'"}]}}'
    echo '{"type":"result","subtype":"success","is_error":false,"result":"'"$said"'"}' ;;
  codex)
    echo '{"type":"thread.started","thread_id":"1"}'
    echo '{"type":"item.completed","item":{"type":"agent_message","text":"'"$said"'"}}'
    echo '{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":1}}' ;;
  agy)
    echo '{"type":"assistant","conversation_id":"1","text":"'"$said"'"}'
    echo '{"type":"result","conversation_id":"1","status":"SUCCESS","num_turns":1}' ;;
esac
