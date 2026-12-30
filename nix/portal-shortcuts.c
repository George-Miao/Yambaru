// XDG GlobalShortcuts v1. Only the private compositor connection can approve
// a subset of a request. Neither raw keys nor app-selected triggers cross it.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <systemd/sd-bus.h>
#include <systemd/sd-event.h>
#include <unistd.h>

#define ROOT "/org/freedesktop/portal/desktop"
#define INTERFACE "org.freedesktop.impl.portal.GlobalShortcuts"
#define SESSION "org.freedesktop.impl.portal.Session"
#define BACKEND "org.freedesktop.impl.portal.desktop.yambaru.shortcuts"
#define FRONTEND "org.freedesktop.portal.Desktop"
#define CONTROL STDOUT_FILENO

// Keep packet bounds in sync with session/input/shortcuts.rs.
#define SLOTS 32
struct shortcut {
	char id[65], description[513], trigger[513];
	bool down;
};

struct session {
	char *path;
	char app[256], frontend[256];
	pid_t pid;
	sd_bus_slot *slot, *request;
	sd_bus_track *client;
	sd_event_source *expiry, *events;
	sd_bus_message *bind;
	struct shortcut keys[SLOTS];
	size_t count;
};

struct broker {
	uint32_t version;
	sd_bus *bus;
	sd_event *loop;
	uint64_t epoch;
	bool ready, announced;
	char receiver[256];
	struct session session;
};

static int edge(struct broker *broker, struct shortcut *key, bool down) {
	struct session *s = &broker->session;
	sd_bus_message *signal = NULL;
	uint64_t now;
	int r = sd_event_now(broker->loop, CLOCK_MONOTONIC, &now);
	if (r >= 0) r = sd_bus_message_new_signal(broker->bus, &signal, ROOT, INTERFACE,
		down ? "Activated" : "Deactivated");
	if (r >= 0) r = sd_bus_message_set_destination(signal, s->frontend);
	if (r >= 0) r = sd_bus_message_append(signal, "osta{sv}", s->path, key->id, now / 1000, 0);
	if (r >= 0) r = sd_bus_send(broker->bus, signal, NULL);
	sd_bus_message_unref(signal);
	if (r >= 0) key->down = down;
	return r;
}

static void close_session(struct broker *broker, bool notify) {
	struct session *s = &broker->session;
	if (!s->path) return;
	sd_event_source_disable_unref(s->expiry);
	sd_event_source_disable_unref(s->events);
	sd_bus_track_unref(s->client);
	sd_bus_slot_unref(s->request);
	if (s->bind) {
		sd_bus_reply_method_return(s->bind, "ua{sv}", 1, 0);
		sd_bus_message_unref(s->bind);
	}
	if (notify) {
		// Balance what actually reached the live client, not edges which
		// may still be queued on a revoked socket. Never use a new owner.
		for (size_t i = 0; i < s->count; ++i) {
			if (s->keys[i].down) edge(broker, &s->keys[i], false);
		}
		sd_bus_message *signal = NULL;
		strcpy(broker->receiver, s->frontend);
		if (sd_bus_message_new_signal(broker->bus, &signal, s->path, SESSION, "Closed") >= 0 &&
				sd_bus_message_set_destination(signal, s->frontend) >= 0) {
			sd_bus_send(broker->bus, signal, NULL);
		}
		sd_bus_message_unref(signal);
	}
	sd_bus_slot_unref(s->slot);
	free(s->path);
	*s = (struct session){0};
}

static int client_gone(sd_bus_track *track, void *data) {
	(void)track;
	close_session(data, true);
	return 0;
}

static int frontend_changed(sd_bus_message *msg, void *data, sd_bus_error *error) {
	(void)msg;
	(void)error;
	close_session(data, false);
	return 0;
}

static int expired(sd_event_source *source, uint64_t time, void *data) {
	(void)source;
	(void)time;
	close_session(data, true);
	return 0;
}

static int stop(sd_bus_message *msg, void *data, sd_bus_error *error) {
	(void)error;
	close_session(data, sd_bus_message_is_method_call(msg, SESSION, "Close") == 0);
	return sd_bus_reply_method_return(msg, "");
}

static const sd_bus_vtable close_vtable[] = {
	SD_BUS_VTABLE_START(0),
	SD_BUS_METHOD("Close", "", "", stop, SD_BUS_VTABLE_UNPRIVILEGED),
	SD_BUS_VTABLE_END
};

// The authenticated frontend builds /session/SENDER/TOKEN. Use credentials
// of that live bus connection, never a PID supplied in the action options.
static bool watch_client(struct broker *broker, const char *path) {
	struct session *s = &broker->session;
	static const char prefix[] = ROOT "/session/";
	if (strncmp(path, prefix, sizeof(prefix) - 1)) return false;
	const char *start = path + sizeof(prefix) - 1;
	char name[256] = ":";
	size_t n = strcspn(start, "/");
	if (!n || n > sizeof(name) - 2 || !start[n]) return false;
	for (size_t i = 0; i < n; ++i) name[i + 1] = start[i] == '_' ? '.' : start[i];
	sd_bus_creds *creds = NULL;
	bool valid = sd_bus_get_name_creds(broker->bus, name, SD_BUS_CREDS_PID, &creds) >= 0 &&
		sd_bus_creds_get_pid(creds, &s->pid) >= 0 && s->pid > 0;
	sd_bus_creds_unref(creds);
	return valid && sd_bus_track_new(broker->bus, &s->client, client_gone, broker) >= 0 &&
		sd_bus_track_add_name(s->client, name) > 0;
}

static int reject(sd_bus_message *msg) {
	return sd_bus_reply_method_return(msg, "ua{sv}", 2, 0);
}

static int create(sd_bus_message *msg, void *data, sd_bus_error *error) {
	(void)error;
	struct broker *broker = data;
	struct session *s = &broker->session;
	const char *handle, *path, *app, *sender = sd_bus_message_get_sender(msg);
	if (!broker->ready || s->path || sd_bus_message_read(msg, "oos", &handle, &path, &app) <= 0 ||
			!*app || strlen(app) >= sizeof(s->app) || strlen(sender) >= sizeof(s->frontend) ||
			!(s->path = strdup(path))) return reject(msg);
	strcpy(s->frontend, sender);
	strcpy(s->app, app);
	if (!watch_client(broker, path) ||
			sd_bus_add_object_vtable(broker->bus, &s->slot, path, SESSION, close_vtable, broker) < 0 ||
			sd_event_add_time_relative(broker->loop, &s->expiry, CLOCK_MONOTONIC,
				120 * 1000000, 0, expired, broker) < 0) {
		close_session(broker, false);
		return reject(msg);
	}
	return sd_bus_reply_method_return(msg, "ua{sv}", 0, 0);
}

static bool matches(struct session *s, const char *path) {
	return s->path && !strcmp(s->path, path) && sd_bus_track_count(s->client) > 0;
}

static int reply(sd_bus_message *msg, const struct session *s) {
	sd_bus_message *out = NULL;
	int r = sd_bus_message_new_method_return(msg, &out);
	if (r >= 0) r = sd_bus_message_append(out, "u", 0);
	if (r >= 0) r = sd_bus_message_open_container(out, 'a', "{sv}");
	if (r >= 0) r = sd_bus_message_open_container(out, 'e', "sv");
	if (r >= 0) r = sd_bus_message_append(out, "s", "shortcuts");
	if (r >= 0) r = sd_bus_message_open_container(out, 'v', "a(sa{sv})");
	if (r >= 0) r = sd_bus_message_open_container(out, 'a', "(sa{sv})");
	for (size_t i = 0; r >= 0 && i < s->count; ++i) {
		const struct shortcut *key = &s->keys[i];
		if (*key->trigger) {
			r = sd_bus_message_append(out, "(sa{sv})", key->id, 2,
				"description", "s", key->description, "trigger_description", "s", key->trigger);
		}
	}
	for (int i = 0; r >= 0 && i < 4; ++i) r = sd_bus_message_close_container(out);
	if (r >= 0) r = sd_bus_send(NULL, out, NULL);
	sd_bus_message_unref(out);
	return r;
}

static int list(sd_bus_message *msg, void *data, sd_bus_error *error) {
	(void)error;
	struct session *s = &((struct broker *)data)->session;
	const char *handle, *path;
	if (sd_bus_message_read(msg, "oo", &handle, &path) <= 0 || !matches(s, path)) return reject(msg);
	return reply(msg, s);
}

static bool read_requested(sd_bus_message *msg, struct session *s) {
	if (sd_bus_message_enter_container(msg, 'a', "(sa{sv})") <= 0) return false;
	while (sd_bus_message_at_end(msg, false) == 0) {
		const char *id;
		if (s->count == SLOTS || sd_bus_message_enter_container(msg, 'r', "sa{sv}") <= 0 ||
				sd_bus_message_read(msg, "s", &id) <= 0 ||
				sd_bus_message_enter_container(msg, 'a', "{sv}") <= 0) return false;
		struct shortcut *key = &s->keys[s->count];
		if (!*id || strlen(id) >= sizeof(key->id)) return false;
		for (size_t i = 0; i < s->count; ++i) {
			if (!strcmp(s->keys[i].id, id)) return false;
		}
		strcpy(key->id, id);
		while (sd_bus_message_at_end(msg, false) == 0) {
			const char *field;
			if (sd_bus_message_enter_container(msg, 'e', "sv") <= 0 ||
					sd_bus_message_read(msg, "s", &field) <= 0) return false;
			if (!strcmp(field, "description")) {
				const char *value;
				if (sd_bus_message_read(msg, "v", "s", &value) <= 0 ||
						strlen(value) >= sizeof(key->description)) return false;
				strcpy(key->description, value);
			} else if (sd_bus_message_skip(msg, "v") < 0) return false;
			if (sd_bus_message_exit_container(msg) < 0) return false;
		}
		if (sd_bus_message_exit_container(msg) < 0 || sd_bus_message_exit_container(msg) < 0) return false;
		++s->count;
	}
	return s->count && sd_bus_message_exit_container(msg) >= 0;
}

// One connected, nonblocking packet socket per BindShortcuts. The first
// packet is the epoch, native PID, then NUL-terminated app and action IDs.
// Write before passing the far end: admission never waits on a client.
static bool offer(struct broker *broker, int grant, int remote) {
	struct session *s = &broker->session;
	uint32_t pid = s->pid;
	struct iovec parts[3 + SLOTS] = {
		{&broker->epoch, sizeof(broker->epoch)}, {&pid, sizeof(pid)},
		{s->app, strlen(s->app) + 1},
	};
	for (size_t i = 0; i < s->count; ++i) {
		parts[i + 3] = (struct iovec){s->keys[i].id, strlen(s->keys[i].id) + 1};
	}
	struct msghdr payload = { .msg_iov = parts, .msg_iovlen = 3 + s->count };
	if (sendmsg(grant, &payload, MSG_NOSIGNAL) < 0) return false;
	union {
		struct cmsghdr align;
		uint8_t data[CMSG_SPACE(sizeof(int))];
	} ancillary = {0};
	struct iovec tag = {"G", 1};
	struct msghdr packet = {
		.msg_iov = &tag, .msg_iovlen = 1,
		.msg_control = ancillary.data, .msg_controllen = sizeof(ancillary.data),
	};
	struct cmsghdr *rights = CMSG_FIRSTHDR(&packet);
	rights->cmsg_level = SOL_SOCKET;
	rights->cmsg_type = SCM_RIGHTS;
	rights->cmsg_len = CMSG_LEN(sizeof(int));
	memcpy(CMSG_DATA(rights), &remote, sizeof(remote));
	return sendmsg(CONTROL, &packet, MSG_DONTWAIT | MSG_NOSIGNAL) == 1;
}

static bool approved(struct session *s, const uint8_t *data, size_t len) {
	// Each selected subset entry is an index followed by the actual
	// compositor-formatted trigger. Never echo a preferred trigger.
	while (len) {
		size_t slot = *data++;
		const uint8_t *end = memchr(data, 0, --len);
		if (slot >= s->count || !end || end == data) return false;
		struct shortcut *key = &s->keys[slot];
		size_t bytes = (size_t)(end - data) + 1;
		if (*key->trigger || bytes > sizeof(key->trigger)) return false;
		memcpy(key->trigger, data, bytes);
		data += bytes;
		len -= bytes;
	}
	return true;
}

static int input(sd_event_source *source, int fd, uint32_t events, void *data) {
	(void)source;
	struct broker *broker = data;
	struct session *s = &broker->session;
	if (events & (EPOLLHUP | EPOLLRDHUP | EPOLLERR)) goto revoke;
	if (s->bind) {
		uint8_t selection[SLOTS * (1 + sizeof(s->keys[0].trigger))];
		ssize_t n = recv(fd, selection, sizeof(selection), MSG_TRUNC);
		if (n <= 0 || (size_t)n > sizeof(selection) || !approved(s, selection, n)) goto revoke;
		int r = reply(s->bind, s);
		s->bind = sd_bus_message_unref(s->bind);
		s->request = sd_bus_slot_unref(s->request);
		s->expiry = sd_event_source_disable_unref(s->expiry);
		if (r < 0) goto revoke;
	} else {
		uint8_t packet;
		if (recv(fd, &packet, 1, MSG_TRUNC) != 1) goto revoke;
		size_t slot = packet & 0x7f;
		bool down = packet & 0x80;
		if (slot >= s->count || !*s->keys[slot].trigger || s->keys[slot].down == down ||
				edge(broker, &s->keys[slot], down) < 0) goto revoke;
	}
	return 0;
revoke:
	close_session(broker, true);
	return 0;
}

static int bind_shortcuts(sd_bus_message *msg, void *data, sd_bus_error *error) {
	(void)error;
	struct broker *broker = data;
	struct session *s = &broker->session;
	const char *handle, *path;
	if (sd_bus_message_read(msg, "oo", &handle, &path) <= 0 || !matches(s, path) || s->events) {
		return reject(msg);
	}
	s->bind = sd_bus_message_ref(msg);
	int pair[2];
	if (!read_requested(msg, s) ||
			sd_bus_add_object_vtable(broker->bus, &s->request, handle,
				"org.freedesktop.impl.portal.Request", close_vtable, broker) < 0 ||
			socketpair(AF_UNIX, SOCK_SEQPACKET | SOCK_NONBLOCK | SOCK_CLOEXEC, 0, pair) < 0) goto deny;
	if (sd_event_add_io(broker->loop, &s->events, pair[0], EPOLLIN | EPOLLRDHUP, input, broker) < 0 ||
			sd_event_source_set_io_fd_own(s->events, true) < 0) {
		close(pair[0]);
		close(pair[1]);
		goto deny;
	}
	bool sent = offer(broker, pair[0], pair[1]);
	close(pair[1]);
	if (sent) return 1;
deny:
	close_session(broker, true);
	return 1;
}

static const sd_bus_vtable methods[] = {
	SD_BUS_VTABLE_START(0),
	SD_BUS_METHOD("CreateSession", "oosa{sv}", "ua{sv}", create, SD_BUS_VTABLE_UNPRIVILEGED),
	SD_BUS_METHOD("BindShortcuts", "ooa(sa{sv})sa{sv}", "ua{sv}", bind_shortcuts, SD_BUS_VTABLE_UNPRIVILEGED),
	SD_BUS_METHOD("ListShortcuts", "oo", "ua{sv}", list, SD_BUS_VTABLE_UNPRIVILEGED),
	SD_BUS_SIGNAL("Activated", "osta{sv}", 0),
	SD_BUS_SIGNAL("Deactivated", "osta{sv}", 0),
	SD_BUS_PROPERTY("version", "u", NULL, offsetof(struct broker, version), SD_BUS_VTABLE_PROPERTY_CONST),
	SD_BUS_VTABLE_END
};

static int check_sender(sd_bus_message *msg, void *data, sd_bus_error *error) {
	(void)data;
	(void)error;
	if (!sd_bus_message_is_method_call(msg, NULL, NULL)) return 0;
	const char *iface = sd_bus_message_get_interface(msg);
	static const char prefix[] = "org.freedesktop.impl.portal.";
	if (iface && strncmp(iface, prefix, sizeof(prefix) - 1)) return 0;
	const char *owner, *sender = sd_bus_message_get_sender(msg);
	sd_bus_creds *creds = NULL;
	bool trusted = sender && sd_bus_get_name_creds(sd_bus_message_get_bus(msg), FRONTEND,
		SD_BUS_CREDS_UNIQUE_NAME, &creds) >= 0 &&
		sd_bus_creds_get_unique_name(creds, &owner) >= 0 && !strcmp(owner, sender);
	sd_bus_creds_unref(creds);
	return trusted ? 0 : -EACCES;
}

static int control(sd_event_source *source, int fd, uint32_t events, void *data) {
	(void)source;
	struct broker *broker = data;
	uint64_t epoch;
	if (events & (EPOLLHUP | EPOLLRDHUP | EPOLLERR) ||
			recv(fd, &epoch, sizeof(epoch), MSG_DONTWAIT) != sizeof(epoch)) {
		return sd_event_exit(broker->loop, 0);
	}
	if (broker->ready && broker->epoch != epoch) close_session(broker, true);
	// The low bit suspends new sessions while locked or without a seat.
	broker->ready = !(epoch & 1);
	broker->epoch = epoch;
	// A replacement must not accept requests until it knows seat policy.
	if (!broker->announced) {
		if (sd_bus_request_name(broker->bus, BACKEND, 0) <= 0 ||
				send(fd, "1", 1, MSG_NOSIGNAL) != 1) return sd_event_exit(broker->loop, EXIT_FAILURE);
		broker->announced = true;
	}
	return 0;
}

int main(int argc, char **argv) {
	struct broker broker = { .version = 1 };
	sd_event_source *parent = NULL;
	(void)argv;
	if (argc != 1 || fcntl(CONTROL, F_SETFD, FD_CLOEXEC) < 0 ||
			sd_event_new(&broker.loop) < 0 || sd_bus_open_user(&broker.bus) < 0 ||
			sd_bus_set_exit_on_disconnect(broker.bus, true) < 0 ||
			sd_bus_attach_event(broker.bus, broker.loop, SD_EVENT_PRIORITY_NORMAL) < 0 ||
			sd_bus_add_filter(broker.bus, NULL, check_sender, NULL) < 0 ||
			sd_bus_add_match(broker.bus, NULL, "sender='org.freedesktop.DBus',type='signal',"
				"interface='org.freedesktop.DBus',member='NameOwnerChanged',"
				"path='/org/freedesktop/DBus',arg0='" FRONTEND "'", frontend_changed, &broker) < 0 ||
			sd_bus_add_object_vtable(broker.bus, NULL, ROOT, INTERFACE, methods, &broker) < 0 ||
			sd_event_add_io(broker.loop, &parent, CONTROL, EPOLLIN | EPOLLRDHUP, control, &broker) < 0 ||
			sd_event_source_set_priority(parent, SD_EVENT_PRIORITY_IMPORTANT) < 0) return EXIT_FAILURE;
	int status = sd_event_loop(broker.loop);
	close_session(&broker, true);
	// Finish a round trip through the original frontend after Closed,
	// never auto-start a replacement. The supervisor bounds this drain.
	if (*broker.receiver) {
		uint32_t version;
		sd_bus_get_property_trivial(broker.bus, broker.receiver, ROOT,
			"org.freedesktop.portal.GlobalShortcuts", "version", NULL, 'u', &version);
	}
	sd_event_source_unref(parent);
	sd_bus_flush_close_unref(broker.bus);
	sd_event_unref(broker.loop);
	return status == EXIT_SUCCESS ? EXIT_SUCCESS : EXIT_FAILURE;
}
