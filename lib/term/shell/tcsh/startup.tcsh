# Assigning home also restores HOME. Never pass the redirect to a child.
set __tern_dir = "$home"
set home = "$TERN_TCSH_HOME"
unsetenv TERN_TCSH_HOME
set __tern_flags = "$KITTY_SHELL_INTEGRATION"
unsetenv KITTY_SHELL_INTEGRATION

# Set defaults *before* the user's rc so their key bindings win.
if ($?prompt) then
    bindkey "^[[H" beginning-of-line
    bindkey "^[OH" beginning-of-line
    bindkey "^[[F" end-of-line
    bindkey "^[OF" end-of-line
    bindkey "^[[1;5D" backward-word
    bindkey "^[[1;5C" forward-word
    bindkey "^H" backward-delete-word
    bindkey "^?" backward-delete-char
    bindkey "^[[3~" delete-char
    bindkey "^[[3;5~" delete-word
    bindkey "^[[A" history-search-backward
    bindkey "^[OA" history-search-backward
    bindkey "^[[B" history-search-forward
    bindkey "^[OB" history-search-forward
    bindkey "^R" i-search-back
    bindkey "^[[Z" complete-word-back
endif
