#include <gtk/gtk.h>
#include <stdint.h>
#include <unistd.h>

static void selected(GtkToggleButton *button, gpointer dialog) {
	if (gtk_toggle_button_get_active(button)) {
		gtk_widget_grab_focus(GTK_WIDGET(button));
		gtk_dialog_set_response_sensitive(dialog, GTK_RESPONSE_ACCEPT, TRUE);
	}
}

int main(int argc, char **argv) {
	g_set_prgname("yambaru-portal-chooser");
	const int count = argc - 1;
	if (count < 1 || count > UINT8_MAX + 1 || !gtk_init_check(NULL, NULL)) {
		return 1;
	}

	// Connector labels contain no spaces. The broker groups them before
	// the private list's strictly numeric "Window N" labels.
	gboolean monitors = !g_str_has_prefix(argv[1], "Window ");
	gboolean windows = g_str_has_prefix(argv[count], "Window ");
	const char *title = !windows ? "Share a monitor" : !monitors ? "Share a window" :
		"Share a monitor or window";
	GtkWidget *window = gtk_dialog_new_with_buttons(title, NULL,
		GTK_DIALOG_MODAL, "_Cancel", GTK_RESPONSE_CANCEL, "_Share", GTK_RESPONSE_ACCEPT, NULL);
	gtk_window_set_resizable(GTK_WINDOW(window), FALSE);
	GtkDialog *dialog = GTK_DIALOG(window);
	gtk_dialog_set_default_response(dialog, GTK_RESPONSE_CANCEL);
	gtk_dialog_set_response_sensitive(dialog, GTK_RESPONSE_ACCEPT, FALSE);
	GtkWidget *box = gtk_dialog_get_content_area(dialog);
	gtk_container_set_border_width(GTK_CONTAINER(box), 18);
	gtk_box_set_spacing(GTK_BOX(box), 10);
	const char *scope = !windows ? "Share the entire selected monitor with the requesting application?"
		: !monitors ? "Share only the selected window with the requesting application?"
		: "Share an entire monitor or just one window with the requesting application?";
	char *text = g_strdup_printf("%s\n%s\nStop sharing with your shortcut (default: Super+Shift+S).",
		scope, monitors ? "New windows may become visible on a shared monitor."
			: "Other windows and the pointer stay hidden.");
	GtkWidget *prompt = gtk_label_new(text);
	g_free(text);
	gtk_label_set_line_wrap(GTK_LABEL(prompt), TRUE);
	gtk_label_set_max_width_chars(GTK_LABEL(prompt), 58);
	gtk_box_pack_start(GTK_BOX(box), prompt, FALSE, FALSE, 0);

	// Only the choices scroll; the scope and confirmation controls stay put.
	GtkWidget *scroll = gtk_scrolled_window_new(NULL, NULL);
	gtk_scrolled_window_set_max_content_height(GTK_SCROLLED_WINDOW(scroll), 180);
	gtk_scrolled_window_set_propagate_natural_height(GTK_SCROLLED_WINDOW(scroll), TRUE);
	gtk_box_pack_start(GTK_BOX(box), scroll, TRUE, TRUE, 0);
	GtkWidget *choices = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
	gtk_container_add(GTK_CONTAINER(scroll), choices);

	// Keep the group's initially active button offscreen. Even a single
	// source requires a selection before Share can be activated.
	GtkWidget *none = gtk_radio_button_new(NULL);
	GtkAccelGroup *keys = gtk_accel_group_new();
	gtk_window_add_accel_group(GTK_WINDOW(window), keys);
	GtkWidget *buttons[UINT8_MAX + 1];
	for (int i = 0; i < count; ++i) {
		const char *label = argv[i + 1];
		char *row = g_strdup_printf("%d. %s%s", i + 1,
			g_str_has_prefix(label, "Window ") ? "" : "Entire monitor: ", label);
		buttons[i] = gtk_radio_button_new_with_label_from_widget(GTK_RADIO_BUTTON(none), row);
		g_free(row);
		gtk_container_add(GTK_CONTAINER(choices), buttons[i]);
		g_signal_connect(buttons[i], "toggled", G_CALLBACK(selected), dialog);
		if (i < 9) {
			gtk_widget_add_accelerator(buttons[i], "clicked", keys, GDK_KEY_1 + i,
				GDK_MOD1_MASK, GTK_ACCEL_VISIBLE);
		}
	}
	gtk_widget_grab_focus(gtk_dialog_get_widget_for_response(dialog, GTK_RESPONSE_CANCEL));
	gtk_widget_show_all(window);
	gtk_window_present(GTK_WINDOW(window));
	if (gtk_dialog_run(dialog) == GTK_RESPONSE_ACCEPT) {
		for (int i = 0; i < count; ++i) {
			if (gtk_toggle_button_get_active(GTK_TOGGLE_BUTTON(buttons[i]))) {
				uint8_t index = i;
				return write(STDOUT_FILENO, &index, 1) == 1 ? 0 : 1;
			}
		}
	}
	return 1;
}
