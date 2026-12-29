#include <atk/atk.h>
#include <atk-bridge.h>
#include <errno.h>
#include <glib-unix.h>
#include <sys/socket.h>
#include <unistd.h>

static AtkObject *root;
static guint (*add_listener)(GSignalEmissionHook, const gchar *);
static char message[256];
static size_t length;
static guint idle;

static AtkObject *get_root(void) {
	return root;
}

static const char *toolkit(void) {
	return "ATK";
}

static gboolean announce(gpointer data) {
	idle = 0;
	size_t size = length;
	length = 0;
	if (size >= sizeof(message)) {
		return G_SOURCE_REMOVE;
	}
	for (size_t i = 0; i < size; ++i) {
		if (!g_ascii_isprint(message[i])) {
			return G_SOURCE_REMOVE;
		}
	}
	message[size] = '\0';

	// Only an open, empty socket authorizes the last packet. A newer
	// packet or a disconnect could have arrived since the last drain.
	char next;
	if (recv(STDIN_FILENO, &next, 1, MSG_DONTWAIT | MSG_PEEK) < 0 && errno == EAGAIN) {
		g_signal_emit_by_name(data, "notification", message, ATK_LIVE_POLITE);
	}
	return G_SOURCE_REMOVE;
}

static void schedule(void) {
	if (!add_listener && !idle && length) {
		idle = g_idle_add(announce, root);
	}
}

// The bridge installs its hooks asynchronously after finding a client.
// Keep the latest packet until then, including one sent before startup.
static guint listen_once(GSignalEmissionHook hook, const gchar *event) {
	guint id = add_listener(hook, event);
	if (id && g_str_has_suffix(event, ":AtkObject:notification")) {
		AtkUtilClass *util = g_type_class_get(ATK_TYPE_UTIL);
		util->add_global_event_listener = add_listener;
		add_listener = NULL;
		schedule();
	}
	return id;
}

static gboolean receive(gint fd, GIOCondition condition, gpointer loop) {
	if (condition & (G_IO_HUP | G_IO_ERR | G_IO_NVAL)) {
		goto closed;
	}
	for (int i = 0; i < 16; ++i) {
		ssize_t size = recv(fd, message, sizeof(message), MSG_DONTWAIT);
		if (size < 0 && errno == EAGAIN) {
			break;
		}
		if (size <= 0) {
			goto closed;
		}
		length = size;
	}
	schedule();
	return G_SOURCE_CONTINUE;

closed:
	g_main_loop_quit(loop);
	return G_SOURCE_REMOVE;
}

int main(void) {
	struct sockaddr_storage peer;
	socklen_t size = sizeof(peer);
	int type;
	socklen_t type_size = sizeof(type);
	if (getpeername(STDIN_FILENO, (struct sockaddr *)&peer, &size) != 0 ||
		peer.ss_family != AF_UNIX ||
		getsockopt(STDIN_FILENO, SOL_SOCKET, SO_TYPE, &type, &type_size) != 0 ||
		type != SOCK_SEQPACKET) {
		return 1;
	}

	g_set_prgname("yambaru-announce");
	g_setenv("ATSPI_DISABLE_P2P", "1", TRUE);
	root = g_object_new(ATK_TYPE_OBJECT, NULL);
	atk_object_set_role(root, ATK_ROLE_APPLICATION);
	atk_object_set_name(root, "Yambaru");
	AtkUtilClass *util = g_type_class_get(ATK_TYPE_UTIL);
	util->get_root = get_root;
	util->get_toolkit_name = toolkit;
	util->get_toolkit_version = atk_get_version;
	add_listener = util->add_global_event_listener;
	util->add_global_event_listener = listen_once;
	if (atk_bridge_adaptor_init(NULL, NULL) != 0) {
		g_object_unref(root);
		return 1;
	}

	GMainLoop *loop = g_main_loop_new(NULL, FALSE);
	g_unix_fd_add(STDIN_FILENO, G_IO_IN | G_IO_HUP | G_IO_ERR | G_IO_NVAL, receive, loop);
	g_main_loop_run(loop);
	if (idle) {
		g_source_remove(idle);
	}
	g_main_loop_unref(loop);
	atk_bridge_adaptor_cleanup();
	g_object_unref(root);
	return 0;
}
