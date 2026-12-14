// Finder launches the operator in Apple's Terminal. Running this same launcher
// from a terminal reuses its TTY. Never parse shell input or change wallet paths.
#include <limits.h>
#include <mach-o/dyld.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int main(void) {
    char executable[PATH_MAX], path[PATH_MAX];
    uint32_t size = sizeof executable;
    if (_NSGetExecutablePath(executable, &size) || !realpath(executable, path)) {
        return EXIT_FAILURE;
    }
    char *name = strrchr(path, '/');
    if (!name || (size_t)(name - path) + sizeof "/npn" > sizeof path) {
        return EXIT_FAILURE;
    }
    strcpy(name, "/npn");
    if (isatty(STDIN_FILENO) && isatty(STDOUT_FILENO)) {
        execl(path, path, (char *)NULL);
    } else {
        execl("/usr/bin/open", "open", "-a", "/System/Applications/Utilities/Terminal.app",
              path, (char *)NULL);
    }
    perror("Cannot open NPN Kora");
    return EXIT_FAILURE;
}
