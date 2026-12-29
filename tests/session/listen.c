// The disposable guest has one Yambaru session. Select its registered application
// before arming the driver, not an arbitrary object with a matching name.
#include <atspi/atspi.h>
#include <glib-unix.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static const char event_type[] = "object:announcement";

static AtspiAccessible *application(AtspiAccessible *desktop, AtspiAccessible *current) {
    int count = atspi_accessible_get_child_count(desktop, NULL);
    if (count < 0)
        exit(1);
    for (int i = 0; i < count; i++) {
        AtspiAccessible *root = atspi_accessible_get_child_at_index(desktop, i, NULL);
        if (!root)
            continue;
        if (root == current)
            return root;
        char *name = atspi_accessible_get_name(root, NULL);
        gboolean match = g_strcmp0(name, "Yambaru") == 0;
        g_free(name);
        if (match && atspi_accessible_get_role(root, NULL) == ATSPI_ROLE_APPLICATION)
            return root;
        g_object_unref(root);
    }
    return NULL;
}

// libatspi tracks desktop ChildrenChanged. In the lock guest observe only
// registration, never subscribe to speech while authentication is active.
static AtspiAccessible *discover(gboolean presence) {
    AtspiAccessible *desktop = atspi_get_desktop(0);
    if (!desktop)
        exit(1);
    AtspiAccessible *current = NULL;
    for (;;) {
        AtspiAccessible *next = application(desktop, current);
        if (next && !presence) {
            g_object_unref(desktop);
            return next;
        }
        if (next != current) {
            // Replacing an active provider without retiring the old one
            // is not an observed absence.
            if ((next && current) || puts(next ? "true" : "false") == EOF || fflush(stdout))
                exit(1);
        }
        g_clear_object(&current);
        current = next;
        g_main_context_iteration(NULL, TRUE);
    }
}

static void announcement(AtspiEvent *event, void *root) {
    if (event->source == root) {
        if (event->sender != root || strcmp(event->type, event_type) ||
            event->detail1 != ATSPI_LIVE_POLITE || event->detail2 != 0 ||
            !G_VALUE_HOLDS_STRING(&event->any_data))
            exit(1);
        const char *text = g_value_get_string(&event->any_data);
        if (!text || !*text || strlen(text) > 255)
            exit(1);
        for (const char *p = text; *p; p++)
            if (!g_ascii_isprint(*p))
                exit(1);
        if (puts(text) == EOF || fflush(stdout))
            exit(1);
    }
    g_boxed_free(ATSPI_TYPE_EVENT, event);
}

static gboolean stop(void *unused) {
    (void)unused;
    atspi_event_quit();
    return G_SOURCE_REMOVE;
}

int main(void) {
    struct stat out;
    gboolean presence = access("/etc/session-test/lock-guest", F_OK) == 0;
    if (getuid() != 1000 || (!presence && access("/etc/session-test/accessibility-guest", F_OK)) ||
        fstat(STDOUT_FILENO, &out) || !S_ISFIFO(out.st_mode))
        return 1;
    alarm(presence ? 180 : 60);
    if (atspi_init() != 0)
        return 1;
    AtspiAccessible *root = discover(presence);
    AtspiEventListener *listener = atspi_event_listener_new(announcement, root, NULL);
    if (!atspi_event_listener_register(listener, event_type, NULL))
        return 1;
    g_unix_signal_add(SIGTERM, stop, NULL);
    if (puts("READY") == EOF || fflush(stdout))
        return 1;
    atspi_event_main();
    gboolean removed = atspi_event_listener_deregister(listener, event_type, NULL);
    g_object_unref(listener);
    g_object_unref(root);
    atspi_exit();
    return removed ? 0 : 1;
}
