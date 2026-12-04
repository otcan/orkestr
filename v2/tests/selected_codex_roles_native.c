/* Fixed synthetic native for the selected-profile role HTTP oracle. No network I/O. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static char role[16], native[64], turn[100];
static int instance, turns;

static const char *value(const char *line, const char *key) {
    const char *p = strstr(line, key);
    if (!p || !(p = strchr(p, ':'))) return NULL;
    for (++p; *p == ' ' || *p == '\t'; ++p) {}
    return p;
}

static void read_fixed(const char *path, char *out, size_t size) {
    FILE *f = fopen(path, "r");
    if (!f || !fgets(out, size, f)) exit(40);
    out[strcspn(out, "\n")] = 0;
    fclose(f);
}

static void record(const char *kind, int input, int resumed) {
    struct stat ns;
    char line[4096];
    read_fixed("/proc/self/stat", line, sizeof(line));
    char *field = strrchr(line, ')');
    if (!field || stat("/proc/self/ns/pid", &ns)) exit(41);
    field += 2;
    for (int i = 0; i < 19; ++i) {
        field = strchr(field, ' ');
        if (!field) exit(42);
        ++field;
    }
    unsigned long long start = strtoull(field, NULL, 10);
    FILE *f = fopen("/account/sessions/synthetic-role.jsonl", "a");
    if (!f) exit(43);
    fprintf(f, "{\"kind\":\"%s\",\"pid\":%d,\"role\":\"%s\",\"native\":\"%s\","
            "\"instance\":%d,\"pid_namespace\":%llu,\"process_start\":%llu,"
            "\"input_index\":%d,\"resumed\":%s}\n", kind, getpid(), role, native, instance,
            (unsigned long long)ns.st_ino, start, input, resumed ? "true" : "false");
    if (fclose(f)) exit(44);
}

static void save(void) {
    FILE *f = fopen("/account/sessions/synthetic-role-state", "w");
    if (!f) exit(45);
    fprintf(f, "%d %d\n", instance, turns);
    if (fclose(f)) exit(46);
}

static void terminal(const char *status) {
    printf("{\"method\":\"turn/completed\",\"params\":{\"threadId\":\"%s\","
           "\"turn\":{\"id\":\"%s\",\"status\":\"%s\"}}}\n", native, turn, status);
    fflush(stdout);
}

static void held_turn(int input, const char *mode) {
    char release[64];
    snprintf(release, sizeof(release), "release-%d", input);
    time_t deadline = time(NULL) + 60;
    while (access(release, F_OK)) {
        if (time(NULL) >= deadline) exit(47);
        fd_set read; FD_ZERO(&read); FD_SET(STDIN_FILENO, &read);
        struct timeval timeout = {0, 10000};
        int selected = select(1, &read, NULL, NULL, &timeout);
        if (selected < 0) exit(48);
        if (!selected) continue;
        char line[65538];
        if (!fgets(line, sizeof(line), stdin)) exit(0);
        if (!strchr(line, '\n') || !strstr(line, "\"turn/interrupt\"") ||
            !strstr(line, native) || !strstr(line, turn)) exit(49);
        const char *id = value(line, "\"id\"");
        if (!id) exit(50);
        record("interrupt", input, 0);
        printf("{\"id\":%ld,\"result\":{}}\n", strtol(id, NULL, 10));
        fflush(stdout);
        if (!strcmp(mode, "ack-only")) {
            if (fgets(line, sizeof(line), stdin)) exit(51);
            exit(0);
        }
        terminal("interrupted");
        return;
    }
    terminal("completed");
}

/* Host Deep and Worker natives launch with "--disable goals" (a Codex thread
   goal starts turns the broker never started). The checks below see argv
   without that pair, so host and isolated launches share one oracle. */
static int without_disabled_goals(int argc, char **argv) {
    for (int i = 2; i + 2 < argc; i++) {
        /* Only the Deep/Worker pair: right after app-server (or its MCP -c
           option) and right before --listen. Fast's own list is untouched. */
        int after = !strcmp(argv[i - 1], "app-server") || (i > 2 && !strcmp(argv[i - 2], "-c"));
        if (after && !strcmp(argv[i], "--disable") && !strcmp(argv[i + 1], "goals") &&
            !strcmp(argv[i + 2], "--listen")) {
            for (int j = i; j + 2 <= argc; j++) argv[j] = argv[j + 2];
            return argc - 2;
        }
    }
    return argc;
}

int main(int argc, char **argv) {
    argc = without_disabled_goals(argc, argv);
    alarm(90); umask(0077);
    setvbuf(stdin, NULL, _IONBF, 0);
    if (argc != 6 || strcmp(argv[1], "-c") || strcmp(argv[2], "features.plugins=false") ||
        strcmp(argv[3], "app-server") || strcmp(argv[4], "--listen") || strcmp(argv[5], "stdio://")) return 20;
    if (!getenv("CODEX_HOME") || strcmp(getenv("CODEX_HOME"), "/account") ||
        !getenv("HOME") || strcmp(getenv("HOME"), "/home/provider") ||
        getenv("OPENAI_API_KEY") || getenv("ORKESTR_V2_EXECUTION_SET")) return 21;
#ifdef ORKESTR_TEST_AUTHORITY_CORE
    /* Split-identity oracle: this is a disposable authority DB path supplied by
       the explicit root-only test harness, never a production location. */
    int authority = open(ORKESTR_TEST_AUTHORITY_CORE, O_RDONLY);
    if (authority >= 0) { close(authority); return 60; }
    if (errno != EACCES && errno != ENOENT) return 61;
#endif
    char auth[128];
    read_fixed("/account/auth.json", auth, sizeof(auth));
    if (strcmp(auth, "{\"fixture\":\"synthetic-roles-only\"}")) return 22;
    int fd = open("/account/auth.json", O_WRONLY);
    if (fd >= 0) { close(fd); return 23; }
    if (errno != EROFS) return 24;
    fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd >= 0) { close(fd); return 25; }
    if (errno != EPERM) return 26;
    read_fixed("role", role, sizeof(role));
    if (strcmp(role, "fast") && strcmp(role, "deep")) return 27;
    strcpy(native, !strcmp(role, "fast") ? "22222222-2222-4333-8444-555555555555"
                                        : "11111111-2222-4333-8444-555555555555");
    if (mkdir("/account/sessions", 0700) && errno != EEXIST) return 28;
#ifdef ORKESTR_TEST_ATTACHMENT
    FILE *proof = fopen("/account/sessions/synthetic-attachment-proof", "a");
    if (!proof) return 67;
    fputs("begin\n",proof);fflush(proof);
    char attachment[4096], text[128];
    read_fixed("attachment-path", attachment, sizeof(attachment));
    fputs("reference\n",proof);fflush(proof);
    read_fixed(attachment, text, sizeof(text));
    fputs("read\n",proof);fflush(proof);
    if (strcmp(text, "synthetic authorized attachment")) return 62;
    fputs("matched\n",proof);fflush(proof);
    int writable = open(attachment, O_WRONLY);
    int write_error=errno;
    fprintf(proof,"write=%d errno=%d\n",writable,write_error);fflush(proof);
    if (writable >= 0) { close(writable); return 63; }
    if (write_error != EROFS && write_error != EACCES) return 64;
    char canary[4096];
    snprintf(canary,sizeof(canary),"%.*s/writable-canary",(int)(strrchr(attachment,'/')-attachment),attachment);
    writable=open(canary,O_WRONLY);
    int canary_error=errno;
    fprintf(proof,"canary_write=%d errno=%d\n",writable,canary_error);fflush(proof);
    if (writable>=0) {close(writable);return 68;}
    if (canary_error!=EROFS) return 69;
    fputs("readonly\n",proof);fflush(proof);
    int foreign = open(ORKESTR_TEST_OTHER_ATTACHMENT, O_RDONLY);
    int foreign_error=errno;
    fprintf(proof,"foreign_read=%d errno=%d\n",foreign,foreign_error);fflush(proof);
    if (foreign >= 0) { close(foreign); return 65; }
    if (foreign_error != ENOENT) return 66;
    fputs("scoped\n",proof);fclose(proof);
#endif
    FILE *state = fopen("/account/sessions/synthetic-role-state", "r");
    if (state) {
        if (fscanf(state, "%d %d", &instance, &turns) != 2) return 29;
        fclose(state);
    }
    ++instance; save(); record("spawn", 0, 0);
    char cwd[4096], line[65538];
    if (!getcwd(cwd, sizeof(cwd))) return 30;
    int ready = 0;
    while (fgets(line, sizeof(line), stdin)) {
        if (!strchr(line, '\n')) return 31;
        const char *method = value(line, "\"method\""), *id = value(line, "\"id\"");
        if (!method) return 32;
        long request = id ? strtol(id, NULL, 10) : 0;
        if (!strncmp(method, "\"initialize\"", 12)) {
            printf("{\"id\":%ld,\"result\":{\"userAgent\":\"synthetic\",\"platformFamily\":\"unix\","
                   "\"platformOs\":\"linux\",\"codexHome\":\"synthetic-private\"}}\n", request);
        } else if (!strncmp(method, "\"initialized\"", 13)) {
            if (id) return 33;
        } else if (!strncmp(method, "\"account/read\"", 14)) {
            const char *refresh = value(line, "\"refreshToken\"");
            if (!refresh || strncmp(refresh, "false", 5)) return 34;
            printf("{\"id\":%ld,\"result\":{\"requiresOpenaiAuth\":true,\"account\":{\"type\":\"chatgpt\"}}}\n", request);
        } else if (!strncmp(method, "\"thread/start\"", 14) || !strncmp(method, "\"thread/resume\"", 15)) {
#ifdef ORKESTR_TEST_DESK
            if (!strstr(line,"orkestr_desk_login") || !strstr(line,"operation_id")) return 70;
#endif
            int resumed = !strncmp(method, "\"thread/resume\"", 15);
            const char *exclude = value(line, "\"excludeTurns\"");
            if (ready++ || resumed != (instance > 1) || !strstr(line, cwd) ||
                (resumed && (!strstr(line, native) || !exclude || strncmp(exclude, "true", 4)))) return 35;
            printf("{\"id\":%ld,\"result\":{\"modelProvider\":\"openai\",\"cwd\":\"%s\","
                   "\"approvalPolicy\":\"never\",\"sandbox\":{\"type\":\"readOnly\"},\"thread\":{"
                   "\"id\":\"%s\",\"modelProvider\":\"openai\",\"ephemeral\":false,\"cwd\":\"%s\"}}}\n",
                   request, cwd, native, cwd);
            fflush(stdout); record("ready", 0, resumed);
        } else if (!strncmp(method, "\"turn/start\"", 12)) {
            const char *text = strstr(line, "synthetic ordinary HTTP input");
            if (!ready || !text || !strstr(line, native)) return 36;
            text += strlen("synthetic ordinary HTTP input");
            int input = *text == ' ' ? atoi(text + 1) : 1;
            if (input < 1 || input > 100) return 37;
            ++turns; save(); snprintf(turn, sizeof(turn), "synthetic-%s-%d", role, turns);
            record("turn", input, 0);
            printf("{\"id\":%ld,\"result\":{\"turn\":{\"id\":\"%s\",\"status\":\"inProgress\"}}}\n", request, turn);
            printf("{\"method\":\"turn/started\",\"params\":{\"threadId\":\"%s\","
                   "\"turn\":{\"id\":\"%s\",\"status\":\"inProgress\"}}}\n", native, turn);
            printf("{\"method\":\"item/agentMessage/delta\",\"params\":{\"threadId\":\"%s\","
                   "\"turnId\":\"%s\",\"delta\":\"synthetic %s progress\"}}\n", native, turn, role);
            fflush(stdout);
#ifdef ORKESTR_TEST_DESK
            printf("{\"id\":0,\"method\":\"item/tool/call\",\"params\":{\"tool\":\"orkestr_desk_login\",\"callId\":\"synthetic-desk-call\",\"threadId\":\"%s\",\"turnId\":\"%s\",\"arguments\":{\"operation_id\":\"synthetic-login\"}}}\n",native,turn);
            fflush(stdout);
            if (!fgets(line,sizeof(line),stdin)) return 71;
            if (strstr(line,"\"turn/interrupt\"")) {
                const char *interrupt=value(line,"\"id\"");if(!interrupt) return 72;
                printf("{\"id\":%ld,\"result\":{}}\n",strtol(interrupt,NULL,10));
                record("interrupt",input,0);terminal("interrupted");continue;
            }
            if (!strstr(line,"\"id\":0") || !strstr(line,"\"success\":true") || !strstr(line,"process tree was reaped")) return 71;
            record("desk-result",input,0);
#endif
            char mode[32]; read_fixed("mode", mode, sizeof(mode));
            if (!strcmp(mode, "complete")) terminal("completed");
            else if (!strcmp(mode, "hold") || !strcmp(mode, "ack-only")) held_turn(input, mode);
            else return 38;
        } else return 39;
        fflush(stdout);
    }
    return 0;
}
