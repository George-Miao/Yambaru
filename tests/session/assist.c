// Guest-only registry observer. These descriptors intentionally expose no
// requests: the test binds both managers but never creates a device.
#define _POSIX_C_SOURCE 200809L
#include <fcntl.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
#include <wayland-client.h>

static const struct wl_interface managers[] = {
    {.name = "zwlr_virtual_pointer_manager_v1", .version = 1},
    {.name = "zwp_virtual_keyboard_manager_v1", .version = 1},
};

struct offers {
    struct wl_proxy *bound[2];
    bool seat;
};

static void global(void *data, struct wl_registry *registry, uint32_t name,
                   const char *interface, uint32_t version) {
    struct offers *offers = data;
    if (!strcmp(interface, "wl_seat")) {
        if (version != 7 || offers->seat)
            exit(1);
        offers->seat = true;
        return;
    }
    struct wl_proxy **bound = offers->bound;
    for (size_t i = 0; i < sizeof(managers) / sizeof(managers[0]); i++) {
        if (strcmp(interface, managers[i].name))
            continue;
        if (version != 1 || bound[i])
            exit(1);
        bound[i] = wl_registry_bind(registry, name, &managers[i], 1);
        if (!bound[i])
            exit(1);
        return;
    }
    exit(1);
}

int main(void) {
    if (getuid() != 1000 || geteuid() != 1000 || access("/etc/session-test/assist-guest", F_OK))
        return 1;
    alarm(60);
    int events = open("/run/user/1000/assist-events", O_WRONLY | O_NONBLOCK | O_NOFOLLOW);
    struct stat st;
    uint32_t pid = getpid();
    // Report even an early or unauthorized launch that fails to connect.
    if (events < 0 || fstat(events, &st) || !S_ISFIFO(st.st_mode) || st.st_uid != getuid() ||
        write(events, &pid, sizeof(pid)) != (ssize_t)sizeof(pid))
        return 1;

    const char *socket = getenv("WAYLAND_SOCKET");
    if (!socket || !*socket || getenv("WAYLAND_DISPLAY"))
        return 1;
    struct wl_display *display = wl_display_connect(NULL);
    if (!display)
        return 1;
    struct wl_registry *registry = wl_display_get_registry(display);
    static const struct wl_registry_listener listener = {.global = global};
    struct offers offers = {0};
    if (!registry || wl_registry_add_listener(registry, &listener, &offers) ||
        wl_display_roundtrip(display) < 0 || !offers.seat || !offers.bound[0] || !offers.bound[1])
        return 1;
    wl_registry_destroy(registry);
    // The first sync preceded the binds made from the registry callback.
    if (wl_display_roundtrip(display) < 0 || write(events, "+", 1) != 1)
        return 1;
    close(events);
    while (wl_display_dispatch(display) >= 0) {
    }
    wl_proxy_destroy(offers.bound[0]);
    wl_proxy_destroy(offers.bound[1]);
    wl_display_disconnect(display);
    return 0;
}
