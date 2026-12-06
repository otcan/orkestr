/* Included by the fixed synthetic Codex native in the Root-stall HTTP test. */
#include <linux/audit.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <stddef.h>
#include <sys/syscall.h>
#include <sys/un.h>

#if defined(__x86_64__)
#define FIXTURE_ARCH AUDIT_ARCH_X86_64
#elif defined(__aarch64__)
#define FIXTURE_ARCH AUDIT_ARCH_AARCH64
#else
#error The synthetic continuation filter requires a supported Linux syscall ABI
#endif

#define ALLOW_SYSCALL(name) \
    BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_##name, 0, 1), \
    BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW)

#define ALLOW_FD_SYSCALL(name, fd) \
    BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_##name, 0, 4), \
    BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, args[0])), \
    BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, fd, 0, 1), \
    BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW), \
    BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EPERM)

static void isolate_continuation(void) {
    /* After trusted synthetic setup, the resumed turn uses its protocol
       pipes and read-only metadata calls (including its release marker).
       It cannot write files, execute programs or connect to MCP. */
    struct sock_filter rules[] = {
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, arch)),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, FIXTURE_ARCH, 1, 0),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_KILL_PROCESS),
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
        ALLOW_FD_SYSCALL(write, STDOUT_FILENO),
        ALLOW_FD_SYSCALL(read, STDIN_FILENO),
#ifdef SYS_access
        ALLOW_SYSCALL(access),
#endif
        ALLOW_SYSCALL(faccessat),
        ALLOW_SYSCALL(faccessat2),
        ALLOW_SYSCALL(fstat),
        ALLOW_SYSCALL(newfstatat),
        ALLOW_SYSCALL(pselect6),
        ALLOW_SYSCALL(clock_gettime),
        ALLOW_SYSCALL(rt_sigreturn),
        ALLOW_SYSCALL(exit),
        ALLOW_SYSCALL(exit_group),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EPERM),
    };
    struct sock_fprog filter = {.len = sizeof(rules) / sizeof(*rules), .filter = rules};
    if (prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &filter) != 0) exit(92);
    if (socket(AF_UNIX, SOCK_STREAM, 0) != -1 || errno != EPERM) exit(93);
    if (open("synthetic-successor-write", O_CREAT | O_WRONLY, 0600) != -1 || errno != EPERM) exit(94);
    char *argv[] = {"./synthetic-unavailable-command", NULL};
    if (execv(argv[0], argv) != -1 || errno != EPERM) exit(95);
}

static void direct_send(void) {
    /* Synthetic native-side send. Its receiver is outside Core and outside
       the managed MCP path, so Core gets no effect evidence about the send. */
    struct sockaddr_un address = {.sun_family = AF_UNIX, .sun_path = "delivery.sock"};
    const char message[] = "synthetic-root-stall:direct answer\n";
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    char receipt;
    if (fd < 0 || connect(fd, (struct sockaddr *)&address, sizeof(address)) ||
        write(fd, message, sizeof(message) - 1) != (ssize_t)sizeof(message) - 1 ||
        read(fd, &receipt, 1) != 1 || receipt != '1') exit(96);
    close(fd);
}
