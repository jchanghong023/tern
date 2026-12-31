// The header uses only the target's libc. Pin this inode across an atomic
// replacement: neither the caller's spelling of argv[0] nor PATH identifies it.
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static char launch[] = {
#embed "launch.sh" suffix(,)
    0
};
static char diagnose[] = {
#embed "diagnose.sh" suffix(,)
    0
};

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "--diagnose")) {
        execl("/bin/sh", "sh", "-c", diagnose, "tern", (char *)NULL);
        perror("tern: cannot run diagnostics");
        return 1;
    }

    int fd = open("/proc/self/exe", O_RDONLY);
    struct stat st;
    if (fd < 0 || fstat(fd, &st) < 0 || lseek(fd, HEADER_BYTES, SEEK_SET) < 0 || dup2(fd, 3) < 0) {
        perror("tern: cannot open embedded runtime");
        return 1;
    }
    if (fd != 3)
        close(fd);
    if (st.st_size != HEADER_BYTES + PAYLOAD_BYTES) {
        fputs("tern: incomplete executable; copy the entire file again\n", stderr);
        return 1;
    }

    char *args[argc + 5];
    args[0] = "sh";
    args[1] = "-c";
    args[2] = launch;
    args[3] = "tern";
    args[4] = PAYLOAD_SHA;
    memcpy(args + 5, argv + 1, argc * sizeof(*argv));
    execv("/bin/sh", args);
    perror("tern: cannot start /bin/sh");
    return 1;
}
