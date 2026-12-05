// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

// The pager pins and verifies the physical working directory, then checks it
// again after capture. It classifies the finished snapshot before displaying it.
enum { snapshot_fd = 4 };

static int same_source(const struct stat *a, const struct stat *b) {
    return a->st_dev == b->st_dev && a->st_ino == b->st_ino &&
           a->st_size == b->st_size && a->st_mode == b->st_mode &&
           a->st_mtim.tv_sec == b->st_mtim.tv_sec &&
           a->st_mtim.tv_nsec == b->st_mtim.tv_nsec &&
           a->st_ctim.tv_sec == b->st_ctim.tv_sec &&
           a->st_ctim.tv_nsec == b->st_ctim.tv_nsec;
}

static int copy_bytes(int source, off_t remaining) {
    char buf[65536];
    while (remaining > 0) {
        size_t want = remaining < (off_t)sizeof(buf) ? (size_t)remaining : sizeof(buf);
        ssize_t count = read(source, buf, want);
        if (count < 0 && errno == EINTR) continue;
        if (count <= 0) return -1;
        for (ssize_t offset = 0; offset < count;) {
            ssize_t n = write(snapshot_fd, buf + offset, (size_t)(count - offset));
            if (n < 0 && errno == EINTR) continue;
            if (n <= 0) return -1;
            offset += n;
        }
        remaining -= count;
    }
    return 0;
}

int main(int argc, char **argv) {
    if (argc != 2 || strncmp(argv[1], "./", 2) != 0) return 1;
    const char *name = argv[1] + 2;
    if (!*name || strchr(name, '/') || !strcmp(name, ".") || !strcmp(name, "..")) return 1;

    struct stat output, named, before, after;
    if (fstat(snapshot_fd, &output) || !S_ISREG(output.st_mode) || output.st_nlink ||
        output.st_uid != geteuid() || (output.st_mode & 0077) || output.st_size ||
        lseek(snapshot_fd, 0, SEEK_CUR) != 0) return 1;
    if (lstat(name, &named) || !S_ISREG(named.st_mode)) return 1;
    int source = open(name, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_NOCTTY);
    if (source < 0 || fstat(source, &before) || !same_source(&named, &before)) return 1;
    if (copy_bytes(source, before.st_size) || fstat(source, &after) ||
        !same_source(&before, &after) || lstat(name, &named) ||
        !same_source(&before, &named) || close(source) || close(snapshot_fd)) return 1;
    return 0;
}
