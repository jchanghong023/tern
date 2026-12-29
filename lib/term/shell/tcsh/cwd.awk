# LC_ALL=C: encode bytes, including newlines and control characters. Read
# the path as data, not an awk assignment (which would decode backslashes).
BEGIN {
    for (i = 1; i < 256; i++) byte[sprintf("%c", i)] = i
    host = ENVIRON["HOST"]
    if (host !~ /^[a-zA-Z0-9._-]+$/) host = "localhost"
    printf "\033]7;file://%s", host
    path = ENVIRON["PWD"]
    for (i = 1; i <= length(path); i++) {
        c = substr(path, i, 1)
        if (c ~ /^[a-zA-Z0-9\/._~-]$/) printf "%s", c
        else printf "%%%02X", byte[c]
    }
    printf "\007"
    exit
}
