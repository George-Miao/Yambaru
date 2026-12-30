// Two ordinary GTK applications in the disposable, offline login guest.
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <gtk/gtk.h>
#include <gdk/gdkwayland.h>
#include <gdk/gdkx.h>
#include <limits.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static const GtkTargetEntry uri = {"text/uri-list", 0, 1};
static const guchar payload[] = "file:///tmp/yambaru.txt\r\n";
static GdkAtom uri_type;
static const char *runtime;
static gboolean source;
static const char *role;

static gboolean command(const char *name) {
    char path[PATH_MAX];
    if ((size_t)snprintf(path, sizeof(path), "%s/drop-%s", runtime, name) >= sizeof(path))
        exit(1);
    return g_file_test(path, G_FILE_TEST_EXISTS);
}

static gboolean guest(void) {
    char *cmdline;
    if (!g_file_get_contents("/proc/cmdline", &cmdline, NULL, NULL))
        return FALSE;
    char **args = g_strsplit_set(cmdline, " \t\n", -1);
    gboolean enabled = g_strv_contains((const gchar *const *)args, "yambaru.x11-drag-test=1");
    g_strfreev(args);
    g_free(cmdline);
    return enabled;
}

static void mark(const char *name) {
    char path[PATH_MAX];
    if ((size_t)snprintf(path, sizeof(path), "%s/drop-%s-%s", runtime,
                         role, name) >= sizeof(path))
        exit(1);
    int fd = open(path, O_WRONLY | O_CREAT | O_EXCL, 0600);
    if (fd < 0 && errno == EEXIST) {
        if (strcmp(name, "drop") == 0)
            mark("duplicate");
        return;
    }
    if (fd < 0 || close(fd) != 0)
        exit(1);
}

static gboolean draw(GtkWidget *widget, cairo_t *cr, gpointer data) {
    (void)widget;
    (void)data;
    cairo_set_source_rgb(cr, strcmp(role, "source") == 0, !source, strcmp(role, "other") == 0);
    cairo_paint(cr);
    return TRUE;
}

// A real X owner can answer after its previous conversion has already
// been cancelled. Delay that one reply until the next request reaches us.
static XSelectionRequestEvent delayed;
static Window sender, recipient;

static GdkFilterReturn inspect_xdnd(GdkXEvent *raw, GdkEvent *event, gpointer data) {
    (void)event;
    GdkDisplay *display = data;
    XEvent *incoming = raw;
    if (incoming->type != SelectionRequest)
        return GDK_FILTER_CONTINUE;
    XSelectionRequestEvent *request = &incoming->xselectionrequest;
    if (request->selection != gdk_x11_get_xatom_by_name_for_display(display, "XdndSelection") ||
        request->target != gdk_x11_atom_to_xatom_for_display(display, uri_type))
        return GDK_FILTER_CONTINUE;
    if (command("delay")) {
        delayed = *request;
        mark("waiting");
        return GDK_FILTER_REMOVE;
    }
    if (delayed.requestor != None) {
        const unsigned char old[] = "file:///tmp/retired.txt\r\n";
        gdk_x11_display_error_trap_push(display);
        XChangeProperty(delayed.display, delayed.requestor, delayed.property, delayed.target,
                        8, PropModeReplace, old, sizeof(old) - 1);
        int error = gdk_x11_display_error_trap_pop(display);
        if (error != BadWindow || request->requestor == delayed.requestor)
            exit(1);
        delayed.requestor = None;
        mark("retired");
    }
    return GDK_FILTER_CONTINUE;
}

// Having received Copy status is not equivalent to a physical release.
static gboolean premature(gpointer data) {
    GdkDisplay *display = data;
    if (!sender || !command("early"))
        return G_SOURCE_CONTINUE;
    Display *x11 = gdk_x11_display_get_xdisplay(display);
    XEvent drop = {0};
    drop.xclient.type = ClientMessage;
    drop.xclient.window = recipient;
    drop.xclient.message_type = gdk_x11_get_xatom_by_name_for_display(display, "XdndDrop");
    drop.xclient.format = 32;
    drop.xclient.data.l[0] = sender;
    drop.xclient.data.l[2] = CurrentTime;
    if (!XSendEvent(x11, drop.xclient.window, False, NoEventMask, &drop))
        exit(1);
    XFlush(x11);
    sender = None;
    return G_SOURCE_REMOVE;
}

static void feedback(GdkDragContext *context, GdkDragAction action, gpointer data) {
    (void)data;
    sender = None;
    if (action != GDK_ACTION_COPY)
        return;
    GdkWindow *origin = gdk_drag_context_get_source_window(context);
    if (GDK_IS_X11_WINDOW(origin)) {
        GdkWindow *destination = gdk_drag_context_get_dest_window(context);
        if (!destination)
            exit(1);
        sender = GDK_WINDOW_XID(origin);
        recipient = GDK_WINDOW_XID(destination);
    }
    mark("offered");
}

static void begin(GtkWidget *widget, GdkDragContext *context, gpointer data) {
    (void)widget;
    (void)data;
    g_signal_connect(context, "action-changed", G_CALLBACK(feedback), NULL);
    // Keep GTK's drag icon invisible over both solid surfaces.
    cairo_surface_t *icon = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, 1, 1);
    gtk_drag_set_icon_surface(context, icon);
    cairo_surface_destroy(icon);
    mark("begin");
}

static void ended(GtkWidget *widget, GdkDragContext *context, gpointer data) {
    (void)data;
    // GTK consumes XDND client messages in its own filter. The last
    // selected action can remain Copy even after a failed XdndFinished.
    sender = None;
    if (GDK_IS_X11_DISPLAY(gtk_widget_get_display(widget)) && !gdk_drag_drop_succeeded(context))
        mark("rejected");
    else if (gdk_drag_context_get_selected_action(context) == GDK_ACTION_COPY)
        mark("copied");
    mark("end");
    if (strcmp(role, "other") == 0)
        gtk_main_quit();
}

static void send_uri(GtkWidget *widget, GdkDragContext *context, GtkSelectionData *selection,
                     guint info, guint time, gpointer data) {
    (void)widget;
    (void)context;
    (void)time;
    (void)data;
    if (info == uri.info && gtk_selection_data_get_target(selection) == uri_type) {
        if (command("hold")) {
            mark("waiting");
            gint64 deadline = g_get_monotonic_time() + 5 * G_TIME_SPAN_SECOND;
            while (command("hold")) {
                if (g_get_monotonic_time() >= deadline)
                    exit(1);
                g_usleep(5000);
            }
        }
        gtk_selection_data_set(selection, uri_type, 8, payload, sizeof(payload) - 1);
        mark("sent");
    }
}

static gboolean failed(GtkWidget *widget, GdkDragContext *context, GtkDragResult result,
                       gpointer data) {
    (void)widget;
    (void)context;
    (void)result;
    (void)data;
    mark("failed");
    return TRUE;
}

static gboolean lower(GtkWidget *widget, gint y) {
    gint height = gtk_widget_get_allocated_height(widget);
    return y * 10 >= height * 3 && y < height;
}

static gboolean compatible(GtkWidget *widget, GdkDragContext *context) {
    return gdk_drag_context_get_actions(context) == GDK_ACTION_COPY &&
           gtk_drag_dest_find_target(widget, context, NULL) == uri_type;
}

static gboolean motion(GtkWidget *widget, GdkDragContext *context, gint x, gint y,
                       guint time, gpointer data) {
    (void)x;
    (void)data;
    gboolean zone = lower(widget, y);
    gboolean accept = zone && compatible(widget, context);
    gdk_drag_status(context, accept ? GDK_ACTION_COPY : 0, time);
    if (accept)
        mark("accept");
    else if (!zone)
        mark("reject");
    return TRUE;
}

// Keep the helper and its X connection alive after the chosen window
// disappears, even if a conversion has not finished yet.
static gboolean withdraw(gpointer window) {
    if (!command("withdraw"))
        return G_SOURCE_CONTINUE;
    if (GDK_IS_WAYLAND_DISPLAY(gtk_widget_get_display(GTK_WIDGET(window)))) {
        gtk_main_quit();
        return G_SOURCE_REMOVE;
    }
    gtk_widget_hide(GTK_WIDGET(window));
    gdk_display_sync(gtk_widget_get_display(GTK_WIDGET(window)));
    mark("hidden");
    return G_SOURCE_REMOVE;
}

static gboolean drop(GtkWidget *widget, GdkDragContext *context, gint x, gint y,
                     guint time, gpointer data) {
    (void)x;
    (void)data;
    mark("drop");
    if (!lower(widget, y) || !compatible(widget, context) ||
        gdk_drag_context_get_selected_action(context) != GDK_ACTION_COPY)
        return FALSE;
    gtk_drag_get_data(widget, context, uri_type, time);
    return TRUE;
}

static void receive_uri(GtkWidget *widget, GdkDragContext *context, gint x, gint y,
                        GtkSelectionData *selection, guint info, guint time, gpointer data) {
    (void)widget;
    (void)x;
    (void)y;
    (void)data;
    if (gtk_selection_data_get_length(selection) < 0) {
        mark("declined");
        gtk_drag_finish(context, FALSE, FALSE, time);
        return;
    }
    gboolean valid = gdk_drag_context_get_selected_action(context) == GDK_ACTION_COPY &&
                     info == uri.info && gtk_selection_data_get_target(selection) == uri_type &&
                     gtk_selection_data_get_data_type(selection) == uri_type &&
                     gtk_selection_data_get_format(selection) == 8 &&
                     gtk_selection_data_get_length(selection) == (gint)sizeof(payload) - 1 &&
                     memcmp(gtk_selection_data_get_data(selection), payload, sizeof(payload) - 1) == 0;
    gtk_drag_finish(context, valid, FALSE, time);
    mark(valid ? "received" : "error");
}

int main(int argc, char **argv) {
    if (argc != 3 || !guest())
        return 1;
    gboolean wayland = strcmp(argv[1], "wayland") == 0;
    role = argv[2];
    source = strcmp(role, "source") == 0 || (wayland && strcmp(role, "other") == 0);
    if ((!wayland && strcmp(argv[1], "x11") != 0) || (!source && strcmp(role, "target") != 0))
        return 1;
    if (!g_setenv("GDK_BACKEND", argv[1], TRUE))
        return 1;
    runtime = g_getenv("XDG_RUNTIME_DIR");
    if (!runtime || !g_path_is_absolute(runtime))
        return 1;
    // An interrupted conversion closes the pipe while GLib is still
    // writing. Keep the client alive to observe the cancellation callback.
    if (signal(SIGPIPE, SIG_IGN) == SIG_ERR)
        return 1;
    gtk_init(NULL, NULL);
    GdkDisplay *display = gdk_display_get_default();
    if (wayland ? !GDK_IS_WAYLAND_DISPLAY(display) : !GDK_IS_X11_DISPLAY(display))
        return 1;

    uri_type = gdk_atom_intern_static_string(uri.target);
    GtkWidget *window = gtk_window_new(GTK_WINDOW_TOPLEVEL);
    gtk_window_set_decorated(GTK_WINDOW(window), FALSE);
    gtk_window_set_default_size(GTK_WINDOW(window), 640, 720);
    g_signal_connect(window, "destroy", G_CALLBACK(gtk_main_quit), NULL);
    GtkWidget *box = gtk_event_box_new();
    gtk_container_add(GTK_CONTAINER(window), box);
    g_signal_connect(box, "draw", G_CALLBACK(draw), NULL);
    if (source) {
        if (!wayland) {
            gdk_window_add_filter(NULL, inspect_xdnd, display);
            g_timeout_add(20, premature, display);
        }
        gtk_drag_source_set(box, GDK_BUTTON1_MASK, &uri, 1, GDK_ACTION_COPY);
        g_signal_connect(box, "drag-begin", G_CALLBACK(begin), NULL);
        g_signal_connect(box, "drag-data-get", G_CALLBACK(send_uri), NULL);
        g_signal_connect(box, "drag-failed", G_CALLBACK(failed), NULL);
        g_signal_connect(box, "drag-end", G_CALLBACK(ended), NULL);
    } else {
        // No implicit status, highlighting, retrieval or finish from GTK.
        gtk_drag_dest_set(box, 0, &uri, 1, GDK_ACTION_COPY);
        g_timeout_add(20, withdraw, window);
        g_signal_connect(box, "drag-motion", G_CALLBACK(motion), NULL);
        g_signal_connect_swapped(box, "drag-leave", G_CALLBACK(mark), "leave");
        g_signal_connect(box, "drag-drop", G_CALLBACK(drop), NULL);
        g_signal_connect(box, "drag-data-received", G_CALLBACK(receive_uri), NULL);
    }
    gtk_widget_show_all(window);
    mark("ready");
    gtk_main();
    return 0;
}
