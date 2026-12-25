#!/usr/bin/env bash
# Shell integration tests for bashrc.bash. Run: bash bashrc.test.bash
set -uo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
rcfile="$script_dir/bashrc.bash"
failures=0
unset VERTA_BLOCKS VERTA_CLI __VERTA_HOOKS_LOADED _verta_block_seen

check() {
  local label="$1" expected="$2" actual="$3"
  if [ "$expected" = "$actual" ]; then
    printf 'ok   %s\n' "$label"
  else
    printf 'FAIL %s: expected %s, got %s\n' "$label" "$expected" "$actual"
    failures=$((failures + 1))
  fi
}

empty_home="$(mktemp -d)"
trap 'rm -rf "$empty_home"' EXIT

# Sources the rc file with a fake environment and runs a probe against it.
integration() {
  local probe="$1" prompt_command="${2-}"
  HOME="$empty_home" VERTA_PROBE="$probe" VERTA_PC="$prompt_command" \
    bash --norc --noprofile -c '
    PS1="user> "
    case "$VERTA_PC" in
      "") ;;
      "("*) eval "PROMPT_COMMAND=$VERTA_PC" ;;
      *) PROMPT_COMMAND="$VERTA_PC" ;;
    esac
    source "$1" >/dev/null 2>&1
    eval "$VERTA_PROBE"
  ' _ "$rcfile" 2>/dev/null
}

contains() {
  case "$1" in *"$2"*) return 0 ;; *) return 1 ;; esac
}

# How many times `$2` appears in `$1`.
count_of() {
  local s="$1" needle="$2" n=0
  while [ "${s#*"$needle"}" != "$s" ]; do
    n=$((n + 1))
    s="${s#*"$needle"}"
  done
  printf '%s' "$n"
}

expect_contains() {
  if contains "$3" "$2"; then check "$1" pass pass; else check "$1" pass "missing: $2 in $3"; fi
}

expect_lacks() {
  if contains "$3" "$2"; then check "$1" pass "unexpected: $2"; else check "$1" pass pass; fi
}

# --- hook installation ------------------------------------------------------
plain="$(integration 'printf "PROMPT_COMMAND:%s\n" "${PROMPT_COMMAND-}"')"
expect_contains "plain bash hooks PROMPT_COMMAND" "PROMPT_COMMAND:_verta_precmd" "$plain"

scalar="$(integration 'printf "%s" "$PROMPT_COMMAND"' 'echo user;')"
expect_contains "scalar PROMPT_COMMAND is kept after the hook" "_verta_precmd;echo user;" "$scalar"

repeated="$(integration 'printf "%s" "$PROMPT_COMMAND"' '_verta_precmd;echo user;')"
expect_contains "an existing hook is not added twice" "_verta_precmd;echo user;" "$repeated"

array_probe='printf "%s|" "${PROMPT_COMMAND[@]}"'
case "${BASH_VERSINFO[0]}.${BASH_VERSINFO[1]}" in
  5.[1-9]*|[6-9].*)
    array="$(integration "$array_probe" '(one two)')"
    check "an array PROMPT_COMMAND gets the hook as an element" "_verta_precmd|one|two|" "$array"
    registered="$(integration "$array_probe" '(one _verta_precmd two)')"
    check "a later hook is not duplicated" "one|_verta_precmd|two|" "$registered"
    similar="$(integration "$array_probe" '(_verta_precmd_helper)')"
    check "another command can share the hook prefix" "_verta_precmd|_verta_precmd_helper|" "$similar"
    # A framework can keep the complete scalar as one array entry.
    for prefix in '_verta_precmd;one' '_verta_precmd'; do
      scalar_entry="$prefix"$'\n'"echo tail"
      promoted="$(integration "$array_probe" "(\"$scalar_entry\")")"
      check "a promoted scalar keeps one hook ($prefix)" "$scalar_entry|" "$promoted"
    done
    ;;
  *)
    old_array="$(integration "$array_probe" '(one two)')"
    check "an old bash array keeps its element 0 as one command" "_verta_precmd;one|two|" "$old_array"
    ;;
esac

# --- the command-start marker ----------------------------------------------
# `\[` and `\]` are readline's: written into PS0 they reach the terminal as
# \001 and \002 in front of the marker, and the host reads the bytes as text.
ps0_hex() {
  printf 'true\n' | HOME="$empty_home" bash --rcfile "$rcfile" -i 2>&1 \
    | od -An -tx1 | tr -d ' \n'
}
if [ "${BASH_VERSINFO[0]}" -gt 4 ] \
   || { [ "${BASH_VERSINFO[0]}" -eq 4 ] && [ "${BASH_VERSINFO[1]}" -ge 4 ]; }; then
  ps0="$(ps0_hex)"
  expect_contains "PS0 marks the command start" "1b5d3133333b43" "$ps0"
  expect_lacks "PS0 carries no readline ignore markers" "011b5d3133333b43" "$ps0"
fi

# --- precmd behaviour -------------------------------------------------------
status_after="$(integration '(exit 7); _verta_precmd >/dev/null; printf "%s" "$?"')"
check "precmd returns the status it was given" 7 "$status_after"

reported="$(integration '(exit 4); _verta_precmd')"
expect_contains "precmd reports the command status" "133;D;4" "$reported"
expect_contains "precmd reports the working directory" "]7;file://" "$reported"
expect_contains "precmd marks the prompt start" "133;A" "$reported"

# The prompt end marker goes in front of the prompt text, once. Whatever
# /etc/profile and the user's rc files left in PS1 stays behind it.
marker='\[\e]133;B\e\\\]'
prompt_once="$(integration 'printf "%s" "$PS1"')"
expect_contains "the prompt carries its end marker" "$marker" "$prompt_once"
check "the prompt carries the marker once" 1 "$(count_of "$prompt_once" "$marker")"
check "the marker leads the prompt" 1 "$(case "$prompt_once" in "$marker"*) echo 1 ;; *) echo 0 ;; esac)"
twice="$(integration '_verta_precmd >/dev/null; printf "%s" "$PS1"')"
check "the end marker is not added twice" "$prompt_once" "$twice"

# Block mode: the host draws its own input bar, so the shell prompt is dropped
# and the markers still come out.
blocks="$(VERTA_BLOCKS=1 integration '_verta_precmd >/dev/null; printf "%s" "$PS1"')"
check "block mode suppresses the shell prompt" '\n\[\e]133;B\e\\\]' "$blocks"

nounset="$(integration 'set -u; unset VERTA_BLOCKS _verta_block_seen; unset PS1; _verta_precmd >/dev/null; printf ok')"
check "the hooks do not abort under set -u" ok "$nounset"

exit $((failures > 0))
