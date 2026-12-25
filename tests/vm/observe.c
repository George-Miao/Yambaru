// Run once per libinput build against the same guest evdev node. Unlike
// debug-events, keep the kernel microsecond timestamp of each decision.
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <libinput.h>
#include <poll.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int acquire(const char *path, int flags, void *data) {
    int fd = open(path, flags);
    return fd < 0 ? -errno : fd;
}

static void release(int fd, void *data) {
    close(fd);
}

static bool record_event(struct libinput_event *event) {
    enum libinput_event_type type = libinput_event_get_type(event);
    switch (type) {
    case LIBINPUT_EVENT_POINTER_BUTTON: {
        struct libinput_event_pointer *p = libinput_event_get_pointer_event(event);
        bool down = libinput_event_pointer_get_button_state(p) == LIBINPUT_BUTTON_STATE_PRESSED;
        printf("%s %" PRIu64 " %u\n", down ? "down" : "up",
               libinput_event_pointer_get_time_usec(p), libinput_event_pointer_get_button(p));
        return !down;
    }
    case LIBINPUT_EVENT_POINTER_MOTION: {
        struct libinput_event_pointer *p = libinput_event_get_pointer_event(event);
        printf("motion %" PRIu64 " %.17g %.17g\n", libinput_event_pointer_get_time_usec(p),
               libinput_event_pointer_get_dx_unaccelerated(p),
               libinput_event_pointer_get_dy_unaccelerated(p));
        break;
    }
    case LIBINPUT_EVENT_GESTURE_SWIPE_BEGIN:
    case LIBINPUT_EVENT_GESTURE_SWIPE_UPDATE:
    case LIBINPUT_EVENT_GESTURE_SWIPE_END: {
        struct libinput_event_gesture *g = libinput_event_get_gesture_event(event);
        bool end = type == LIBINPUT_EVENT_GESTURE_SWIPE_END;
        const char *kind = type == LIBINPUT_EVENT_GESTURE_SWIPE_BEGIN ? "begin" : "swipe";
        if (end)
            kind = libinput_event_gesture_get_cancelled(g) ? "cancel" : "end";
        printf("%s %" PRIu64 " %d", kind, libinput_event_gesture_get_time_usec(g),
               libinput_event_gesture_get_finger_count(g));
        if (type == LIBINPUT_EVENT_GESTURE_SWIPE_UPDATE)
            printf(" %.17g %.17g %.17g %.17g", libinput_event_gesture_get_dx(g),
                   libinput_event_gesture_get_dy(g),
                   libinput_event_gesture_get_dx_unaccelerated(g),
                   libinput_event_gesture_get_dy_unaccelerated(g));
        putchar('\n');
        return end && !libinput_event_gesture_get_cancelled(g);
    }
    case LIBINPUT_EVENT_DEVICE_ADDED:
        puts("ready");
        fflush(stdout);
        break;
    default:
        fprintf(stderr, "unexpected libinput event %d\n", type);
        exit(1);
    }
    return false;
}

int main(int argc, char **argv) {
    if (argc != 3)
        return 1;
    const struct libinput_interface interface = { acquire, release };
    struct libinput *li = libinput_path_create_context(&interface, NULL);
    struct libinput_device *pad = libinput_path_add_device(li, argv[1]);
    enum libinput_config_tap_state tap = !strcmp(argv[2], "on") ?
        LIBINPUT_CONFIG_TAP_ENABLED : LIBINPUT_CONFIG_TAP_DISABLED;
    enum libinput_config_3fg_drag_state drag = LIBINPUT_CONFIG_3FG_DRAG_ENABLED_3FG;
    if (!pad || libinput_device_config_tap_set_enabled(pad, tap) ||
        libinput_device_config_3fg_drag_set_enabled(pad, drag) ||
        libinput_device_config_tap_get_enabled(pad) != tap ||
        libinput_device_config_3fg_drag_get_enabled(pad) != drag)
        return 1;

    struct pollfd fd = { .fd = libinput_get_fd(li), .events = POLLIN };
    bool done = false;
    do {
        if (libinput_dispatch(li) < 0)
            return 1;
        struct libinput_event *event;
        while ((event = libinput_get_event(li))) {
            done |= record_event(event);
            libinput_event_destroy(event);
        }
    } while (!done && poll(&fd, 1, 5000) > 0);
    libinput_unref(li);
    return done ? 0 : 1;
}
