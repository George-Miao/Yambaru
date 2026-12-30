# Only the desktop-launched client in the disposable mixed-scale guest.
if {[tk windowingsystem] ne "x11" || $tcl_platform(user) ne "pilot" ||
        [info script] ne "/etc/session-test/x11-scale.tcl" ||
        ![file isfile /etc/session-test/x11-mixed-guest] ||
        ![info exists env(XDG_RUNTIME_DIR)] || $env(XDG_RUNTIME_DIR) ne "/run/user/1000" ||
        ![file owned $env(XDG_RUNTIME_DIR)]} {exit 1}
set boot [open /proc/cmdline]
if {"yambaru.x11-mixed-test=1" ni [split [read $boot]]} {exit 1}
close $boot

set marker $env(XDG_RUNTIME_DIR)/x11-geometry
set keys 0
set clicks 0
set x -1
set y -1
proc publish {} {
    global marker keys clicks x y
    set focused [expr {[focus] eq ".input"}]
    set out [file tempfile tmp $marker]
    puts $out [list [winfo width .] [winfo height .] $focused $keys $clicks $x $y]
    close $out
    file rename -force $tmp $marker
}
proc changed {} {
    after cancel publish
    after idle publish
}

# With no insets, the canvas and the toplevel share the same pixel origin.
canvas .colors -width 640 -height 480 -borderwidth 0 -highlightthickness 0 -background #ff0000
pack .colors -fill both -expand 1
foreach {corner color} {right #00ff00 bottom #0000ff both #ffff00} {
    .colors create rectangle 0 0 0 0 -tags $corner -fill $color -outline {}
}
bind .colors <Configure> {
    set midX [expr {%w / 2}]
    set midY [expr {%h / 2}]
    .colors coords right $midX 0 %w $midY
    .colors coords bottom 0 $midY $midX %h
    .colors coords both $midX $midY %w %h
    changed
}
bind .colors <Expose> changed
bind .colors <ButtonRelease-1> {
    set x %x
    set y %y
    incr clicks
    changed
}

entry .input -width 8 -background black -foreground white -show * \
    -insertbackground white -insertofftime 0 -borderwidth 0 -highlightthickness 0
place .input -relx 0.5 -rely 0.5 -anchor center
bind .input <Map> {focus .input}
bind .input <FocusIn> changed
bind .input <FocusOut> changed

# Check the result of the stock Entry keypress binding, never the event text.
proc inserted {prefix} {
    if {[string length $prefix] == $::keys + 1 && [.input get] eq $prefix} {
        incr ::keys
        # Each confirmed edit must also reach a different image on screen.
        .colors itemconfigure right -fill [lindex {#00ffff #ff00ff #ffffff} [expr {$::keys - 1}]]
        changed
    }
}
foreach {key prefix} {a a b ab c abc} {
    bind .input <KeyRelease-$key> [list inserted $prefix]
}
