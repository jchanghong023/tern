# Some tcsh builds (LOGINFIRST) read .login before .tcshrc. In either
# order restore the user's home before running their startup code.
if ($?TERN_TCSH_HOME) then
    set __tern_login_first
    source "$home/startup.tcsh"
    if (-r "$home/.login") source "$home/.login"
    set __tern_home = "$home"
    set home = "$__tern_dir"
else
    set home = "$__tern_home"
    unset __tern_home
    if ($?__tern_default_history) unset histfile __tern_default_history
    if (-r "$home/.login") then
        alias postcmd "$__tern_postcmd"; source "$home/.login"; set __tern_postcmd = "`alias postcmd`"; unalias postcmd
    endif
    if ($?prompt) source "$__tern_dir/tern.tcsh"
endif
