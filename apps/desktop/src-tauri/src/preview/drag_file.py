# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Drag the fixture file from a GTK window to the given X11 coordinates."""

import subprocess
import sys
from pathlib import Path

import gi

gi.require_version("Gdk", "3.0")
gi.require_version("Gtk", "3.0")
from gi.repository import Gdk, GLib, Gtk

file, x, y = sys.argv[1:]
uri = Path(file).as_uri()
window = Gtk.Window(type=Gtk.WindowType.POPUP)
window.move(0, 0)
source = Gtk.EventBox()
source.add(Gtk.Label(label="Fixture file"))
source.set_size_request(100, 64)
targets = [Gtk.TargetEntry.new("text/uri-list", 0, 0)]
source.drag_source_set(Gdk.ModifierType.BUTTON1_MASK, targets, Gdk.DragAction.COPY)
sent = False


def provide_file(_widget, _context, selection, _info, _time):
    global sent
    sent = selection.set_uris([uri])


def drag():
    subprocess.Popen([
        "xdotool", "mousemove", "20", "30", "mousedown", "1", "sleep", "0.1",
        "mousemove", "55", "30", "sleep", "0.2",
        "mousemove", x, str(int(y) - 20), "sleep", "0.3", "mousemove", x, y,
        "sleep", "0.4", "mouseup", "1",
    ])
    return False


source.connect("drag-data-get", provide_file)
source.connect("drag-end", lambda *_: Gtk.main_quit())
window.add(source)
window.show_all()
GLib.timeout_add(200, drag)
GLib.timeout_add_seconds(8, Gtk.main_quit)
Gtk.main()
if not sent:
    sys.exit("The drop target did not request the fixture file")
