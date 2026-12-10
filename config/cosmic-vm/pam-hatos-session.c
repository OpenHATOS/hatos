#include <errno.h>
#include <fcntl.h>
#include <security/pam_modules.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#define REGISTRY "/run/hatos-cosmic"

static int registered_session(pam_handle_t *handle, pid_t *session) {
    const char *user = NULL;
    int result = pam_get_user(handle, &user, NULL);
    if (result != PAM_SUCCESS)
        return result;
    *session = 0;
    if (user == NULL || strcmp(user, "cosmic") != 0)
        return PAM_SUCCESS;
    if (geteuid() != 0)
        return PAM_SESSION_ERR;
    *session = getsid(0);
    return *session > 1 ? PAM_SUCCESS : PAM_SESSION_ERR;
}

static int session_path(pam_handle_t *handle, char *path, size_t size, pid_t *session) {
    int result = registered_session(handle, session);
    if (result != PAM_SUCCESS || *session == 0)
        return result;
    int length = snprintf(path, size, REGISTRY "/%ld", (long) *session);
    return length < 0 || (size_t)length >= size ? PAM_SESSION_ERR : PAM_SUCCESS;
}

PAM_EXTERN int pam_sm_open_session(pam_handle_t *handle, int flags, int argc, const char **argv) {
    (void)flags;
    (void)argc;
    (void)argv;
    pid_t session;
    char path[64];
    int result = session_path(handle, path, sizeof path, &session);
    if (result != PAM_SUCCESS || session == 0)
        return result;
    int file = open(path, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600);
    if (file < 0)
        return PAM_SESSION_ERR;
    if (close(file) < 0) {
        unlink(path);
        return PAM_SESSION_ERR;
    }
    dprintf(STDOUT_FILENO, "HATOS COSMIC PAM opened session %ld\n", (long) session);
    return PAM_SUCCESS;
}

PAM_EXTERN int pam_sm_close_session(pam_handle_t *handle, int flags, int argc, const char **argv) {
    (void)flags;
    (void)argc;
    (void)argv;
    pid_t session;
    char path[64];
    int result = session_path(handle, path, sizeof path, &session);
    if (result != PAM_SUCCESS || session == 0)
        return result;
    if (unlink(path) < 0 && errno != ENOENT)
        return PAM_SESSION_ERR;
    dprintf(STDOUT_FILENO, "HATOS COSMIC PAM closed session %ld\n", (long) session);
    return PAM_SUCCESS;
}
