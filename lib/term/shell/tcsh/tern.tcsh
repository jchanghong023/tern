# Chain the user's hooks without evaluating their output.
alias __tern_post "$__tern_postcmd"
alias __tern_pre "`alias precmd`"

if ($?TERN_PATH_PREPEND) then
    set __tern_path = ($path:q)
    setenv PATH "$TERN_PATH_PREPEND"
    unsetenv TERN_PATH_PREPEND
    foreach __tern_entry ($__tern_path:q)
        if (":${PATH}:" !~ *":${__tern_entry}:"*) set path = ($path:q "$__tern_entry")
    end
    unset __tern_path __tern_entry
endif

alias __tern_cwd ''
if (" $__tern_flags " !~ *" no-cwd "*) then
    # Cache the encoded bytes, not whether the terminal still knows them:
    # a child may have reported its own directory during the command.
    set __tern_last_dir = ""
    alias __tern_cwd 'if ("$cwd" != "$__tern_last_dir") set __tern_report = `/usr/bin/env LC_ALL=C /usr/bin/awk -f "$__tern_dir/cwd.awk"`; set __tern_last_dir = "$cwd"; glob "$__tern_report"'
endif
if (" $__tern_flags " !~ *" no-prompt-mark "*) then
    # glob is tcsh's raw, newline-free output builtin, independent of echo_style.
    set __tern_esc = "`/usr/bin/printf '\033'`"
    set __tern_bel = "`/usr/bin/printf '\007'`"
    set __tern_bs = "`/usr/bin/printf '\010'`"
    set __tern_running = 0
    # Let commands (notably venv activation) and user hooks see the original
    # prompt. Empty input can reach precmd again without a postcmd.
    set __tern_plain = "$prompt"
    set __tern_wrapped = "$prompt"
    alias __tern_restore 'if ("$prompt" == "$__tern_wrapped") set prompt = "$__tern_plain"'
    # tcsh drops a trailing %{literal%} unless followed by a normal cell.
    # Write the prompt's final space, mark the input cell, back up, then
    # redraw that same space so the editor counts it exactly once.
    alias __tern_trim 'set __tern_text = "$prompt"; if ("$prompt" =~ *" ") set __tern_text = "${prompt}__tern_end"; if ("$prompt" =~ *" ") set __tern_text = "$__tern_text:s/ __tern_end//"'
    alias __tern_wrap 'set __tern_plain = "$prompt"; __tern_trim; set prompt = "%{${__tern_esc}]133;A${__tern_bel}%}${__tern_text}%{ ${__tern_esc}]133;B${__tern_bel}${__tern_bs}%} "; set __tern_wrapped = "$prompt"'
    alias __tern_done 'if ($__tern_running) glob "${__tern_esc}]133;D;${__tern_status}${__tern_bel}"; set __tern_running = 0'
    alias __tern_prompt 'set __tern_status = $status; __tern_done; __tern_restore; set status = $__tern_status; __tern_pre; __tern_cwd; __tern_wrap'
    alias __tern_start 'set __tern_status = $status; __tern_restore; set status = $__tern_status; __tern_post; if ($__tern_running == 0) glob "${__tern_esc}]133;C${__tern_bel}"; set __tern_running = 1'
else
    alias __tern_prompt '__tern_pre; __tern_cwd'
    alias __tern_start '__tern_post'
endif

# Arm postcmd only at the first prompt, never for the tail of startup.
alias precmd 'set __tern_status = $status; alias postcmd __tern_start; alias precmd __tern_prompt; set status = $__tern_status; __tern_prompt'
