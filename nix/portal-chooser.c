#include <gtk/gtk.h>
#include <unistd.h>

static void selected(GtkToggleButton *button, gpointer dialog) {
	if (gtk_toggle_button_get_active(button)) {
		gtk_dialog_set_response_sensitive(dialog, GTK_RESPONSE_ACCEPT, TRUE);
	}
}

int main(int argc, char **argv) {
	g_set_prgname("yambaru-portal-chooser");
	if (argc < 2 || argc > 17 || !gtk_init_check(NULL, NULL)) {
		return 1;
	}

	GtkWidget *window = gtk_dialog_new_with_buttons("Share a monitor", NULL,
		GTK_DIALOG_MODAL, "_Cancel", GTK_RESPONSE_CANCEL, "_Share", GTK_RESPONSE_ACCEPT, NULL);
	GtkDialog *dialog = GTK_DIALOG(window);
	gtk_dialog_set_default_response(dialog, GTK_RESPONSE_CANCEL);
	gtk_dialog_set_response_sensitive(dialog, GTK_RESPONSE_ACCEPT, FALSE);
	GtkWidget *box = gtk_dialog_get_content_area(dialog);
	gtk_container_set_border_width(GTK_CONTAINER(box), 18);
	gtk_box_set_spacing(GTK_BOX(box), 10);
	gtk_container_add(GTK_CONTAINER(box), gtk_label_new(
		"Share the entire selected monitor with the requesting application?\n"
		"New windows may become visible. Stop sharing with your shortcut (default: Super+Shift+S)."));

	// Keep the group's initially active button offscreen. Even a single
	// monitor requires a selection before Share can be activated.
	GtkWidget *none = gtk_radio_button_new(NULL);
	GtkAccelGroup *keys = gtk_accel_group_new();
	gtk_window_add_accel_group(GTK_WINDOW(window), keys);
	GtkWidget *buttons[16];
	for (int i = 0; i < argc - 1; ++i) {
		char *text = g_strdup_printf("%d. %s", i + 1, argv[i + 1]);
		buttons[i] = gtk_radio_button_new_with_label_from_widget(GTK_RADIO_BUTTON(none), text);
		g_free(text);
		gtk_container_add(GTK_CONTAINER(box), buttons[i]);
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
		for (unsigned char i = 0; i < argc - 1; ++i) {
			if (gtk_toggle_button_get_active(GTK_TOGGLE_BUTTON(buttons[i]))) {
				return write(STDOUT_FILENO, &i, 1) == 1 ? 0 : 1;
			}
		}
	}
	return 1;
}
