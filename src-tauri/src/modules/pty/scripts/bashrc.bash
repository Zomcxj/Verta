# verta-shell-integration (bashrc)
#
# Differences vs zsh integration:
# - We emulate login-shell init manually (/etc/profile, profile files) because
#   bash ignores --rcfile when started with -l.
# - Pre-exec marker uses PS0 (bash 4.4+). On older bash (macOS default 3.2) we
#   skip it: a fragile DEBUG-trap alternative would clobber the user's own
#   traps and interact badly with debuggers.

if [ -z "${__VERTA_HOOKS_LOADED-}" ]; then
  __VERTA_HOOKS_LOADED=1

  [ -f /etc/profile ] && source /etc/profile
  [ -f /etc/bashrc ] && source /etc/bashrc
  if [ -f "$HOME/.bash_profile" ]; then
    source "$HOME/.bash_profile"
  elif [ -f "$HOME/.bash_login" ]; then
    source "$HOME/.bash_login"
  elif [ -f "$HOME/.profile" ]; then
    source "$HOME/.profile"
  fi
  # .bashrc may have been sourced already by .bash_profile; sourcing again is
  # safe for idempotent rc files (the common case). If yours has side effects
  # on reload, guard with a flag.
  [ -f "$HOME/.bashrc" ] && source "$HOME/.bashrc"

  _verta_prompt_end='\[\e]133;B\e\\\]'
  if [ "${BASH_VERSINFO[0]:-0}" -lt 4 ] \
     || { [ "${BASH_VERSINFO[0]:-0}" -eq 4 ] && [ "${BASH_VERSINFO[1]:-0}" -lt 4 ]; }; then
    unset VERTA_BLOCKS
    _verta_prompt_end='\[\e]133;B;terax_blocks=0\e\\\]'
  fi

  if [ -n "${VERTA_CLI-}" ] && [ -x "${VERTA_CLI-}" ]; then
    verta() {
      command "$VERTA_CLI" "$@"
    }
  fi

  _verta_urlencode() {
    local LC_ALL=C s="$1" i c
    for (( i=0; i<${#s}; i++ )); do
      c="${s:i:1}"
      case "$c" in
        [a-zA-Z0-9/._~-]) printf '%s' "$c" ;;
        *) printf '%%%02X' "'$c" ;;
      esac
    done
  }

  _verta_precmd() {
    local _verta_ret=$?
    printf '\e]133;D;%s\e\\' "$_verta_ret"
    printf '\e]7;file://%s%s\e\\' "${HOSTNAME:-$(uname -n 2>/dev/null)}" "$(_verta_urlencode "$PWD")"
    if [ -n "${VERTA_BLOCKS-}" ]; then
      # Host renders its own input bar: suppress the shell prompt (B marker
      # only) and reserve header/gap rows, mirroring the zsh integration.
      if [ -n "${_verta_block_seen-}" ]; then
        PS1='\n\n\[\e]133;B\e\\\]'
      else
        PS1='\n\[\e]133;B\e\\\]'
      fi
    elif [ -z "${__VERTA_PS1_INJECTED-}" ]; then
      PS1="${_verta_prompt_end}${PS1-}"
      __VERTA_PS1_INJECTED=1
    fi
    printf '\e]133;A\e\\'
    return "$_verta_ret"
  }

  # bash 5.1 runs every element of an array PROMPT_COMMAND; older versions run
  # only element 0, where the array has to be treated as one command string.
  _verta_pc_runs_arrays() {
    [ "${BASH_VERSINFO[0]:-0}" -gt 5 ] \
      || { [ "${BASH_VERSINFO[0]:-0}" -eq 5 ] && [ "${BASH_VERSINFO[1]:-0}" -ge 1 ]; }
  }

  # Bash versions that execute all entries also expose variable attributes
  # without a fork. Testing index 1 misses empty, single and sparse arrays.
  _verta_pc_is_array() {
    if _verta_pc_runs_arrays; then
      # Attribute expansion on an unset array trips nounset; restore options
      # automatically when this function returns.
      local -
      set +u
      [[ ${PROMPT_COMMAND@a} == *a* ]]
    else
      [ -n "${PROMPT_COMMAND[1]+set}" ]
    fi
  }

  if _verta_pc_is_array; then
    if _verta_pc_runs_arrays; then
      _verta_has_precmd=
      for _verta_command in "${PROMPT_COMMAND[@]}"; do
        # A prompt framework may wrap our old scalar in one array entry.
        case "$_verta_command" in
          _verta_precmd|'_verta_precmd;'*|_verta_precmd$'\n'*)
            _verta_has_precmd=1
            break
            ;;
        esac
      done
      if [ -z "$_verta_has_precmd" ]; then
        PROMPT_COMMAND=(_verta_precmd "${PROMPT_COMMAND[@]}")
      fi
      unset _verta_has_precmd _verta_command
    else
      case "${PROMPT_COMMAND[0]-}" in
        *_verta_precmd*) ;;
        *) PROMPT_COMMAND[0]="_verta_precmd${PROMPT_COMMAND[0]:+;${PROMPT_COMMAND[0]}}" ;;
      esac
    fi
  else
    case "${PROMPT_COMMAND:-}" in
      *_verta_precmd*) ;;
      *) PROMPT_COMMAND="_verta_precmd${PROMPT_COMMAND:+;$PROMPT_COMMAND}" ;;
    esac
  fi

  # Pre-exec marker via PS0 (bash 4.4+). PS0 is expanded just before a command
  # runs: cleaner than a DEBUG trap, which would clobber user traps and fire
  # on every command including inside PROMPT_COMMAND.
  if [ "${BASH_VERSINFO[0]:-0}" -gt 4 ] \
     || { [ "${BASH_VERSINFO[0]:-0}" -eq 4 ] && [ "${BASH_VERSINFO[1]:-0}" -ge 4 ]; }; then
    if [ -n "${VERTA_BLOCKS-}" ]; then
      # PS0 only expands, never executes: the arithmetic inside the array
      # subscript sets the seen flag while the unset array expands to nothing.
      # `\[` and `\]` are readline's, not PS0's: they would be written out as
      # \001 and \002 in front of the marker.
      PS0='${_verta_noop[$((_verta_block_seen=1))]-}\e]133;C\e\\'"${PS0:-}"
    else
      PS0='\e]133;C\e\\'"${PS0:-}"
    fi
  fi

  _verta_precmd
fi
:
