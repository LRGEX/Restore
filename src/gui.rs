#![allow(unused_imports)]
use std::os::windows::process::CommandExt;
slint::slint! {
    import { Button, LineEdit, VerticalBox, HorizontalBox, ScrollView } from "std-widgets.slint";

    export struct FolderEntry {
        path: string,
        name: string,
        auto_restore: string,
        is_game: bool,
        has_kept: bool,
        kept_tooltip: string,
    }

    export struct GameSaveEntry {
        name: string,
        path: string,
        reason: string,
        note: string,
        selected: bool,
    }

    export struct VersionEntry {
        display: string,
        is_kept: bool,
    }

    component MenuItem inherits Rectangle {
        in property <string> label;
        callback clicked();
        height: 30px;
        background: ta.has-hover ? #282828 : transparent;
        Text {
            text: label;
            color: #f0f0f0;
            vertical-alignment: center;
        }
        ta := TouchArea {
            clicked => { root.clicked(); }
        }
    }

    component TickBox inherits VerticalLayout {
        in property <bool> checked;
        in property <length> box-size: 20px;
        alignment: center;
        horizontal-stretch: 0;

        Rectangle {
            width: box-size;
            height: box-size;
            border-radius: 3px;
            background: checked ? #cb803c : transparent;
            border-width: 2px;
            border-color: #cb803c;

            if checked : Path {
                width: 100%;
                height: 100%;
                viewbox-x: 0;
                viewbox-y: 0;
                viewbox-width: 20;
                viewbox-height: 20;
                fill: transparent;
                stroke: #1e1e1e;
                stroke-width: 2.5px;
                MoveTo { x: 4.5; y: 10.5; }
                LineTo { x: 8.5; y: 14.5; }
                LineTo { x: 15.5; y: 6.0; }
            }
        }
    }

    export component App inherits Window {
        title: "LRGEX Restore " + root.app-version;
        icon: @image-url("../assets/app-icon.png");
        preferred-width: 560px;
        preferred-height: 700px;
        min-width: 560px;
        max-width: 560px;
        min-height: 700px;
        max-height: 700px;
        background: #1e1e1e;

        in-out property <string> health-text: " Checking...";
        in-out property <color> health-color: #4caf50;
        in-out property <string> status-text: "";
        in-out property <string> source-text: "";
        in-out property <[FolderEntry]> folders: [];
        in-out property <string> rc-label: "Right-Click Sync: OFF";
        in-out property <bool> menu-open: false;
        in-out property <int> selected-index: -1;
        in-out property <bool> versions-visible: false;
        in-out property <bool> versions-has-before-restore: false;
        in-out property <[VersionEntry]> versions-list: [];
        in-out property <[VersionEntry]> versions-saved-list: [];
        in-out property <[VersionEntry]> versions-older-list: [];
        in-out property <int> versions-saved-count: 0;
        in-out property <string> versions-saved-title: "";
        in-out property <string> versions-saved-hint: "";
        in-out property <string> versions-older-title: "";

        // v1.7.2: Find Game Saves — checkbox selection panel
        in-out property <bool> findgames-visible: false;
        in-out property <[GameSaveEntry]> findgames-list: [];
        in-out property <bool> findgames-all-checked: true;
        callback findgames-confirm();
        callback findgames-cancel();
        callback findgames-toggle-all(bool);
        callback findgames-toggle(int);
        in-out property <int> selected-version: -1;
        in-out property <string> app-version: "";
        in-out property <string> versions-title: "Versions";
        in-out property <bool> input-visible: false;
        in-out property <bool> restore-visible: false;
        in-out property <bool> about-visible: false;
        in-out property <string> restore-msg: "";
        in-out property <bool> restore-done: false;
        in-out property <bool> operation-running: false;
        in-out property <bool> restore-failed: false;
        callback restore-ok();
        in-out property <string> input-title: "";
        in-out property <string> input-prompt: "";
        in-out property <string> input-value: "";
        in-out property <int> input-mode: 0;  // 0=interval, 1=maxversions, 2=exclusions, 3=unlink

        callback browse-clicked();
        callback link-clicked();
        callback restore-clicked();
        callback toggle-clicked();
        callback remove-clicked();
        callback log-clicked();
        callback rightclick-clicked();
        callback health-clicked();
        callback export-clicked();
        callback import-clicked();
        callback interval-clicked();
        callback maxversions-clicked();
        callback exclusions-clicked();
        callback uninstall-clicked();
        callback versions-clicked(int);
        callback restore-version();
        callback delete-version();
        callback find-games-clicked();
        callback repair-paths-clicked();
        callback preview-version();
        callback close-versions();
        callback input-ok();
        callback input-cancel();

        VerticalBox {
            spacing: 12px;

            // Tools menu bar
            HorizontalLayout {
                height: 32px;
                spacing: 0px;
                Rectangle {
                    width: 72px;
                    height: 30px;
                    background: root.menu-open ? #cb803c : #2d2d2d;
                    Text {
                        text: "Tools";
                        color: root.menu-open ? white : #f0f0f0;
                        horizontal-alignment: center;
                        vertical-alignment: center;
                        font-weight: 700;
                    }
                    TouchArea { clicked => { root.menu-open = !root.menu-open; } }
                }
                // About button
                Rectangle {
                    width: 60px;
                    height: 30px;
                    background: about-ta.has-hover ? #2d2d2d : transparent;
                    border-radius: 4px;
                    Text {
                        text: "About";
                        color: about-ta.has-hover ? #cb803c : #f0f0f0;
                        horizontal-alignment: center;
                        vertical-alignment: center;
                        font-weight: 700;
                    }
                    about-ta := TouchArea { clicked => { root.about-visible = true; } }
                }
            }

            // Logo (centered, smaller)
            HorizontalLayout {
                alignment: center;
                Image { source: @image-url("../assets/logo.png"); width: 240px; height: 50px; image-fit: contain; }
            }
            HorizontalLayout {
                alignment: center;
                Text { text: "Restore"; font-size: 32px; font-weight: 900; color: #b3b3b3; letter-spacing: 1px; }
            }
            HorizontalLayout {
                alignment: center;
                Text { text: "v" + root.app-version; font-size: 11px; color: #888; }
            }
            HorizontalLayout {
                alignment: center;
                Text { text: "Never lose your folders after reinstalling Windows."; font-size: 11px; color: #777; }
            }

            // Health lamp
            Rectangle {
                horizontal-stretch: 1;
                height: 28px;
                background: root.health-color;
                Text {
                    text: root.health-text;
                    width: parent.width;
                    color: white;
                    font-weight: 700;
                    font-size: 11px;
                    vertical-alignment: center;
                    horizontal-alignment: center;
                    overflow: elide;
                }
            }

            // Source input
            HorizontalBox {
                spacing: 6px;
                LineEdit {
                    placeholder-text: "Folder to protect...";
                    text <=> root.source-text;
                    width: 440px;
                }
                Button { text: "Browse"; clicked => { root.browse-clicked(); } }
            }

            // Backed up folders list (right under source input, shows full paths)
            Text { text: root.folders.length > 0 ? "✓ " + root.folders.length + " folders protected" : "No folders protected yet"; color: root.folders.length > 0 ? #4caf50 : #888; font-size: 12px; font-weight: 700; }

            // Column headers
            HorizontalLayout {
                height: 18px;
                spacing: 0px;
                Text { text: "Folder"; color: #777; font-size: 9px; vertical-alignment: center; horizontal-stretch: 1; }
                Text { text: "Game"; color: #777; font-size: 9px; vertical-alignment: center; horizontal-alignment: center; width: 34px; }
                Text { text: "Auto"; color: #777; font-size: 9px; vertical-alignment: center; horizontal-alignment: center; width: 30px; }
                Text { text: "Versions"; color: #777; font-size: 9px; vertical-alignment: center; horizontal-alignment: center; width: 68px; }
            }

            ScrollView {
                vertical-stretch: 1;
                min-height: 130px;
                VerticalBox {
                    for entry[i] in root.folders : Rectangle {
                        height: 38px;
                        background: i == root.selected-index ? #2d2d2d : #252525;
                        // Left accent bar (orange when selected, invisible otherwise)
                        Rectangle {
                            x: 0px;
                            width: 3px;
                            height: parent.height;
                            background: i == root.selected-index ? #cb803c : transparent;
                        }
                        TouchArea { clicked => { root.selected-index = root.selected-index == i ? -1 : i; root.source-text = root.selected-index == i ? entry.path : ""; } }
                        HorizontalLayout {
                            Rectangle { width: 10px; }
                            VerticalLayout {
                                horizontal-stretch: 1;
                                alignment: center;
                                spacing: 1px;
                                Text {
                                    text: entry.name;
                                    color: i == root.selected-index ? #cb803c : #f0f0f0;
                                    font-size: 13px;
                                    overflow: elide;
                                }
                                Text {
                                    text: entry.path;
                                    color: #5a5a5a;
                                    font-size: 9px;
                                    overflow: elide;
                                }
                            }
                            // Game lamp: green if game saves detected, dark otherwise
                            Rectangle {
                                width: 34px;
                                height: parent.height;
                                Rectangle {
                                    x: (parent.width - self.width) / 2;
                                    y: (parent.height - self.height) / 2;
                                    width: 10px; height: 10px;
                                    border-radius: 5px;
                                    background: entry.is_game ? #4caf50 : #444;
                                }
                            }
                            Text {
                                text: entry.auto_restore;
                                color: entry.auto_restore == "ON" ? #4caf50 : #888;
                                vertical-alignment: center;
                                width: 30px;
                                horizontal-alignment: center;
                            }
                            Rectangle {
                                width: 68px;
                                height: 20px;
                                y: 4px;
                                background: vbtn.has-hover ? #3a3a3a : #2d2d2d;
                                border-radius: 3px;
                                Text { text: "Versions"; color: #cb803c; font-size: 10px; horizontal-alignment: center; vertical-alignment: center; }
                                if entry.has_kept : Rectangle {
                                    x: parent.width - 7px;
                                    y: 2px;
                                    width: 6px;
                                    height: 6px;
                                    border-radius: 3px;
                                    background: #ff9800;
                                }
                                vbtn := TouchArea { clicked => { root.versions-clicked(i); } }
                                if vbtn.has-hover && entry.has_kept : Rectangle {
                                    width: min(hint-text.preferred-width + 16px, 420px);
                                    height: 22px;
                                    x: -self.width - 6px;
                                    y: -1px;
                                    background: #111;
                                    border-radius: 3px;
                                    border-width: 1px;
                                    border-color: #ff9800;
                                    hint-text := Text {
                                        x: 8px;
                                        width: parent.width - 16px;
                                        height: parent.height;
                                        text: entry.kept_tooltip;
                                        color: #ffcc80;
                                        font-size: 10px;
                                        horizontal-alignment: center;
                                        vertical-alignment: center;
                                        overflow: elide;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Action buttons (at the bottom — all equal width)
            HorizontalBox {
                spacing: 12px;
                Rectangle {
                    horizontal-stretch: 1; min-width: 250px; height: 32px;
                    background: bk-hover.has-hover ? #3a3a3a : #2d2d2d;
                    border-radius: 4px;
                    Text { text: "Protect Folder"; color: #cb803c; horizontal-alignment: center; vertical-alignment: center; font-weight: 700; }
                    bk-hover := TouchArea { clicked => { root.link-clicked(); } }
                    // Tooltip on hover
                    if bk-hover.has-hover : Rectangle {
                        y: -28px; x: 0px; width: 220px; height: 22px;
                        background: #111;
                        border-radius: 3px; border-width: 1px; border-color: #555;
                        Text { text: "Protect this folder now"; color: #ccc; font-size: 10px; horizontal-alignment: center; vertical-alignment: center; }
                    }
                }
                Rectangle {
                    horizontal-stretch: 1; min-width: 250px; height: 32px;
                    background: rs-hover.has-hover ? #3a3a3a : #2d2d2d;
                    border-radius: 4px;
                    Text { text: "Restore Now"; color: #cb803c; horizontal-alignment: center; vertical-alignment: center; font-weight: 700; }
                    rs-hover := TouchArea { clicked => { root.restore-clicked(); } }
                    if rs-hover.has-hover : Rectangle {
                        y: -28px; x: 0px; width: 220px; height: 22px;
                        background: #111; border-radius: 3px; border-width: 1px; border-color: #555;
                        Text { text: "Restore this folder from your backup"; color: #ccc; font-size: 10px; horizontal-alignment: center; vertical-alignment: center; }
                    }
                }
            }
            HorizontalBox {
                spacing: 12px;
                Rectangle {
                    horizontal-stretch: 1; min-width: 250px; height: 32px;
                    background: tg-hover.has-hover ? #3a3a3a : #2d2d2d;
                    border-radius: 4px;
                    Text { text: "Toggle Auto-Restore"; color: #f0f0f0; horizontal-alignment: center; vertical-alignment: center; }
                    tg-hover := TouchArea { clicked => { root.toggle-clicked(); } }
                    if tg-hover.has-hover : Rectangle {
                        y: -28px; x: 0px; width: 240px; height: 22px;
                        background: #111; border-radius: 3px; border-width: 1px; border-color: #555;
                        Text { text: "Enable/disable automatic restore after format"; color: #ccc; font-size: 10px; horizontal-alignment: center; vertical-alignment: center; }
                    }
                }
                Rectangle {
                    horizontal-stretch: 1; min-width: 250px; height: 32px;
                    background: rm-hover.has-hover ? #3a3a3a : #2d2d2d;
                    border-radius: 4px;
                    Text { text: "Stop Protecting"; color: #f0f0f0; horizontal-alignment: center; vertical-alignment: center; }
                    rm-hover := TouchArea { clicked => { root.remove-clicked(); } }
                    if rm-hover.has-hover : Rectangle {
                        y: -28px; x: 0px; width: 200px; height: 22px;
                        background: #111; border-radius: 3px; border-width: 1px; border-color: #555;
                        Text { text: "Stop protecting this folder — your files are NOT deleted"; color: #ccc; font-size: 10px; horizontal-alignment: center; vertical-alignment: center; }
                    }
                }
            }

            Text { text: root.status-text; color: #cb803c; font-size: 12px; wrap: word-wrap; horizontal-stretch: 1; }
        }

        // Tools dropdown overlay
        if root.menu-open : Rectangle {
            x: 0px;
            y: 0px;
            width: root.width;
            height: root.height;
            background: transparent;
            TouchArea { clicked => { root.menu-open = false; } }

            Rectangle {
                x: 8px;
                y: 40px;
                width: 240px;
                height: menu-lines.preferred-height;
                background: #191919;
                border-radius: 4px;
                border-width: 1px;
                border-color: #3a3a3a;

                menu-lines := VerticalLayout {
                    MenuItem {
                        label: "Junction Health Check";
                        clicked => { root.health-clicked(); root.menu-open = false; }
                    }
                    Rectangle { height: 1px; background: #3a3a3a; }
                    MenuItem {
                        label: "Export Configuration";
                        clicked => { root.export-clicked(); root.menu-open = false; }
                    }
                    MenuItem {
                        label: "Import Configuration";
                        clicked => { root.import-clicked(); root.menu-open = false; }
                    }
                    Rectangle { height: 1px; background: #3a3a3a; }
                    MenuItem {
                        label: root.rc-label;
                        clicked => { root.rightclick-clicked(); root.menu-open = false; }
                    }
                    Rectangle { height: 1px; background: #3a3a3a; }
                    MenuItem {
                        label: "View Sync Log";
                        clicked => { root.log-clicked(); root.menu-open = false; }
                    }
                    MenuItem {
                        label: "Set Sync Interval...";
                        clicked => { root.interval-clicked(); root.menu-open = false; }
                    }
                    MenuItem {
                        label: "Find Game Saves...";
                        clicked => { root.find-games-clicked(); root.menu-open = false; }
                    }
                    MenuItem {
                        label: "Repair Missing Folders...";
                        clicked => { root.repair-paths-clicked(); root.menu-open = false; }
                    }
                    MenuItem {
                        label: "Set Max Versions...";
                        clicked => { root.maxversions-clicked(); root.menu-open = false; }
                    }
                    MenuItem {
                        label: "Manage Exclusions...";
                        clicked => { root.exclusions-clicked(); root.menu-open = false; }
                    }
                    Rectangle { height: 1px; background: #3a3a3a; }
                    MenuItem {
                        label: "Unlink from Windows...";
                        clicked => { root.uninstall-clicked(); root.menu-open = false; }
                    }
                }
            }
        }

        // Versions overlay panel
        if root.versions-visible : Rectangle {
            x: 0px;
            y: 0px;
            width: root.width;
            height: root.height;
            background: rgba(0, 0, 0, 0.75);

            Rectangle {
                x: (root.width - self.width) / 2;
                y: (root.height - self.height) / 2;
                width: root.versions-has-before-restore ? 420px : 360px;
                height: 420px;
                background: #1e1e1e;
                border-radius: 8px;
                border-width: 1px;
                border-color: #3a3a3a;

                VerticalLayout {
                    padding: 16px;
                    spacing: 12px;

                    Text {
                        text: root.versions-title;
                        font-size: 16px;
                        font-weight: 800;
                        color: #b3b3b3;
                        horizontal-alignment: center;
                        overflow: elide;
                    }

                    Rectangle { height: 1px; background: #3a3a3a; }

                    if !root.versions-has-before-restore : ScrollView {
                        vertical-stretch: 1;
                        VerticalLayout {
                            spacing: 2px;
                            for entry[i] in root.versions-list : Rectangle {
                                height: 30px;
                                background: i == root.selected-version ? #cb803c : (vta.has-hover ? #2d2d2d : transparent);
                                border-radius: 3px;
                                vta := TouchArea { clicked => { root.selected-version = i; } }
                                Text {
                                    text: entry.display;
                                    color: i == root.selected-version ? white : (entry.is_kept ? #ffb74d : #f0f0f0);
                                    vertical-alignment: center;
                                    overflow: elide;
                                }
                            }
                        }
                    }

                    if root.versions-has-before-restore : ScrollView {
                        vertical-stretch: 1;
                        VerticalLayout {
                            alignment: start;
                            spacing: 10px;
                            Rectangle {
                                background: #252019;
                                border-radius: 6px;
                                border-width: 1px;
                                border-color: #ff9800;
                                VerticalLayout {
                                    alignment: start;
                                    padding: 10px;
                                    spacing: 4px;
                                    Text {
                                        text: root.versions-saved-title;
                                        font-size: 13px;
                                        font-weight: 700;
                                        color: #ffb74d;
                                    }
                                    Text {
                                        text: root.versions-saved-hint;
                                        font-size: 11px;
                                        color: #9e9e9e;
                                        wrap: word-wrap;
                                    }
                                    Rectangle { height: 4px; }
                                    for entry[i] in root.versions-saved-list : Rectangle {
                                        height: 30px;
                                        background: i == root.selected-version ? #cb803c : (svta.has-hover ? #332a1e : transparent);
                                        border-radius: 3px;
                                        svta := TouchArea { clicked => { root.selected-version = i; } }
                                        Text {
                                            x: 6px;
                                            width: parent.width - 12px;
                                            height: parent.height;
                                            text: entry.display;
                                            color: i == root.selected-version ? white : #ffb74d;
                                            font-size: 12px;
                                            vertical-alignment: center;
                                            overflow: elide;
                                        }
                                    }
                                }
                            }
                            if root.versions-older-list.length > 0 : VerticalLayout {
                                alignment: start;
                                spacing: 2px;
                                Text {
                                    text: root.versions-older-title;
                                    font-size: 12px;
                                    font-weight: 700;
                                    color: #b3b3b3;
                                }
                                for entry[i] in root.versions-older-list : Rectangle {
                                    height: 30px;
                                    background: (i + root.versions-saved-count) == root.selected-version ? #cb803c : (ovta.has-hover ? #2d2d2d : transparent);
                                    border-radius: 3px;
                                    ovta := TouchArea { clicked => { root.selected-version = i + root.versions-saved-count; } }
                                    Text {
                                        x: 6px;
                                        width: parent.width - 12px;
                                        height: parent.height;
                                        text: entry.display;
                                        color: (i + root.versions-saved-count) == root.selected-version ? white : #f0f0f0;
                                        font-size: 12px;
                                        vertical-alignment: center;
                                        overflow: elide;
                                    }
                                }
                            }
                        }
                    }

                    if !root.versions-has-before-restore : HorizontalLayout {
                        spacing: 12px;
                        alignment: center;
                        Rectangle {
                            width: 100px; height: 30px;
                            background: pbtn.has-hover ? #3a3a3a : #2d2d2d;
                            border-radius: 4px;
                            Text { text: "Preview"; color: #cb803c; horizontal-alignment: center; vertical-alignment: center; font-weight: 700; }
                            pbtn := TouchArea { clicked => { root.preview-version(); } }
                        }
                        Rectangle {
                            width: 100px; height: 30px;
                            background: rbtn.has-hover ? #d89554 : #cb803c;
                            border-radius: 4px;
                            Text { text: "Restore"; color: white; horizontal-alignment: center; vertical-alignment: center; font-weight: 700; }
                            rbtn := TouchArea { clicked => { root.restore-version(); } }
                        }
                        Rectangle {
                            width: 100px; height: 30px;
                            background: cbtn.has-hover ? #3a3a3a : #2d2d2d;
                            border-radius: 4px;
                            Text { text: "Close"; color: #f0f0f0; horizontal-alignment: center; vertical-alignment: center; }
                            cbtn := TouchArea { clicked => { root.close-versions(); } }
                        }
                    }
                    if root.versions-has-before-restore : HorizontalLayout {
                        spacing: 8px;
                        alignment: center;
                        Rectangle {
                            width: 76px; height: 30px;
                            background: pbtn2.has-hover ? #3a3a3a : #2d2d2d;
                            border-radius: 4px;
                            Text { text: "Preview"; color: #cb803c; horizontal-alignment: center; vertical-alignment: center; font-weight: 700; }
                            pbtn2 := TouchArea { clicked => { root.preview-version(); } }
                        }
                        Rectangle {
                            width: 76px; height: 30px;
                            background: rbtn2.has-hover ? #d89554 : #cb803c;
                            border-radius: 4px;
                            Text { text: "Restore"; color: white; horizontal-alignment: center; vertical-alignment: center; font-weight: 700; }
                            rbtn2 := TouchArea { clicked => { root.restore-version(); } }
                        }
                        Rectangle {
                            width: 76px; height: 30px;
                            background: dbtn.has-hover ? #5a2626 : #3a2222;
                            border-radius: 4px;
                            Text { text: "Delete"; color: #ff8a80; horizontal-alignment: center; vertical-alignment: center; font-weight: 700; }
                            dbtn := TouchArea { clicked => { root.delete-version(); } }
                        }
                        Rectangle {
                            width: 76px; height: 30px;
                            background: cbtn2.has-hover ? #3a3a3a : #2d2d2d;
                            border-radius: 4px;
                            Text { text: "Close"; color: #f0f0f0; horizontal-alignment: center; vertical-alignment: center; }
                            cbtn2 := TouchArea { clicked => { root.close-versions(); } }
                        }
                    }
                }
            }
        }

        // Input dialog overlay
        // v1.7.2: Find Game Saves — checkbox selection overlay
        if root.findgames-visible : Rectangle {
            x: 0px; y: 0px; width: root.width; height: root.height;
            background: rgba(0, 0, 0, 0.75);
            TouchArea { clicked => {} }  // block click-through

            Rectangle {
                x: (root.width - self.width) / 2;
                y: (root.height - self.height) / 2;
                width: 520px;
                height: 420px;
                background: #1e1e1e;
                border-radius: 8px;
                border-width: 1px;
                border-color: #3a3a3a;

                VerticalLayout {
                    padding: 16px;
                    spacing: 12px;

                    Text {
                        text: "Found " + root.findgames-list.length + " save location(s)";
                        color: white;
                        font-size: 16px;
                        font-weight: 700;
                    }

                    // Select All / Deselect All toggle
                    Rectangle {
                        height: 34px;
                        border-radius: 4px;
                        background: ta.has-hover ? #2a2a2a : #252525;
                        border-width: 1px; border-color: #3a3a3a;
                        ta := TouchArea {
                            clicked => { root.findgames-toggle-all(!root.findgames-all-checked); }
                        }
                        HorizontalLayout {
                            padding-left: 10px; spacing: 8px;
                            TickBox {
                                checked: root.findgames-all-checked;
                                box-size: 18px;
                            }
                            Text {
                                text: root.findgames-all-checked ? "Deselect All" : "Select All";
                                color: #aaa; font-size: 13px;
                                vertical-alignment: center;
                            }
                        }
                    }

                    // Scrollable list of found saves with checkboxes
                    Flickable {
                        vertical-stretch: 1;
                        VerticalLayout {
                            spacing: 6px;
                            for entry[i] in root.findgames-list : Rectangle {
                                height: 60px;
                                border-radius: 4px;
                                background: ta2.has-hover ? #2a2a2a : transparent;
                                border-width: 1px;
                                border-color: entry.selected ? #cb803c : #333;
                                ta2 := TouchArea {
                                    clicked => {
                                        root.findgames-toggle(i);
                                    }
                                }
                                HorizontalLayout {
                                    padding-left: 10px; padding-right: 10px;
                                    spacing: 10px;
                                    VerticalLayout {
                                        alignment: center; spacing: 2px;
                                        horizontal-stretch: 1;
                                        Text {
                                            text: entry.name;
                                            color: white; font-size: 13px; font-weight: 600;
                                            overflow: elide;
                                        }
                                        HorizontalLayout {
                                            spacing: 8px;
                                            Text {
                                                text: entry.reason;
                                                color: #888; font-size: 11px;
                                                horizontal-stretch: 1;
                                                overflow: elide;
                                            }
                                            if entry.note != "" : Text {
                                                text: entry.note;
                                                color: #ffb74d; font-size: 11px; font-weight: 600;
                                                horizontal-stretch: 0;
                                            }
                                        }
                                        Text {
                                            text: entry.path;
                                            color: #aaa; font-size: 10px;
                                            overflow: elide;
                                        }
                                    }
                                    TickBox {
                                        checked: entry.selected;
                                    }
                                }
                            }
                        }
                    }

                    // Buttons
                    HorizontalLayout {
                        alignment: center; spacing: 12px;
                        Rectangle {
                            width: 140px; height: 36px; border-radius: 4px;
                            background: btnAdd.has-hover ? #d4883f : #cb803c;
                            btnAdd := TouchArea { clicked => { root.findgames-confirm(); } }
                            Text { text: "Add Selected"; color: white; font-size: 13px; font-weight: 700; horizontal-alignment: center; vertical-alignment: center; }
                        }
                        Rectangle {
                            width: 100px; height: 36px; border-radius: 4px;
                            background: btnCancel.has-hover ? #444 : #3a3a3a;
                            border-width: 1px; border-color: #555;
                            btnCancel := TouchArea { clicked => { root.findgames-cancel(); } }
                            Text { text: "Cancel"; color: #aaa; font-size: 13px; horizontal-alignment: center; vertical-alignment: center; }
                        }
                    }
                }
            }
        }

        if root.input-visible : Rectangle {
            x: 0px; y: 0px;
            width: root.width; height: root.height;
            background: rgba(0, 0, 0, 0.75);
            TouchArea { clicked => { } }

            Rectangle {
                x: (root.width - self.width) / 2;
                y: (root.height - self.height) / 2;
                width: 380px;
                height: 180px;
                background: #1e1e1e;
                border-radius: 8px;
                border-width: 1px;
                border-color: #3a3a3a;

                VerticalLayout {
                    padding: 16px;
                    spacing: 12px;

                    Text {
                        text: root.input-title;
                        font-size: 16px;
                        font-weight: 800;
                        color: #b3b3b3;
                    }
                    Text {
                        text: root.input-prompt;
                        font-size: 12px;
                        color: #aaa;
                        wrap: word-wrap;
                    }
                    LineEdit {
                        text <=> root.input-value;
                        placeholder-text: "Enter value...";
                    }

                    HorizontalLayout {
                        spacing: 12px;
                        alignment: end;
                        Rectangle {
                            width: 80px; height: 30px;
                            background: okbtn.has-hover ? #d89554 : #cb803c;
                            border-radius: 4px;
                            Text { text: "OK"; color: white; horizontal-alignment: center; vertical-alignment: center; font-weight: 700; }
                            okbtn := TouchArea { clicked => { root.input-ok(); } }
                        }
                        Rectangle {
                            width: 80px; height: 30px;
                            background: cnclbtn.has-hover ? #3a3a3a : #2d2d2d;
                            border-radius: 4px;
                            Text { text: "Cancel"; color: #f0f0f0; horizontal-alignment: center; vertical-alignment: center; }
                            cnclbtn := TouchArea { clicked => { root.input-cancel(); } }
                        }
                    }
                }
            }
        }

        // Restore overlay — impossible to miss
        if root.restore-visible : Rectangle {
            x: 0px; y: 0px;
            width: root.width; height: root.height;
            background: rgba(0, 0, 0, 0.85);
            TouchArea { clicked => { } }

            Rectangle {
                x: (root.width - self.width) / 2;
                y: (root.height - self.height) / 2;
                width: 460px;
                height: 280px;
                background: #1e1e1e;
                border-radius: 8px;
                border-width: 1px;
                border-color: #cb803c;

                VerticalLayout {
                    padding: 24px;
                    spacing: 12px;

                    Text {
                        text: root.restore-done ? (root.restore-failed ? "Restore Failed" : "Restore Complete") : "Restoring...";
                        font-size: 18px;
                        font-weight: 800;
                        color: root.restore-done ? (root.restore-failed ? #f44336 : #4caf50) : #cb803c;
                        horizontal-alignment: center;
                        horizontal-stretch: 1;
                    }
                    Text {
                        text: root.restore-msg;
                        font-size: 12px;
                        color: #f0f0f0;
                        horizontal-alignment: center;
                        horizontal-stretch: 1;
                        wrap: word-wrap;
                    }
                    if root.restore-done : HorizontalLayout {
                        alignment: center;
                        Rectangle {
                            width: 80px; height: 28px;
                            background: rokbtn.has-hover ? #d89554 : #cb803c;
                            border-radius: 4px;
                            Text { text: "OK"; color: white; horizontal-alignment: center; vertical-alignment: center; font-weight: 700; }
                            rokbtn := TouchArea { clicked => { root.restore-ok(); } }
                        }
                    }
                }
            }

        }

        // About overlay — sibling of restore overlay (not nested inside)
        if root.about-visible : Rectangle {
            x: 0px; y: 0px;
            width: root.width; height: root.height;
            background: rgba(0, 0, 0, 0.85);
            TouchArea { clicked => { } }

            Rectangle {
                x: (root.width - self.width) / 2;
                y: (root.height - self.height) / 2;
                width: 360px;
                height: 380px;
                background: #1e1e1e;
                border-radius: 8px;
                border-width: 1px;
                border-color: #cb803c;

                VerticalLayout {
                    alignment: center;
                    spacing: 14px;

                    HorizontalLayout {
                        alignment: center;
                        Image {
                            source: @image-url("../assets/logo.png");
                            width: 200px; height: 48px;
                            image-fit: contain;
                        }
                    }

                    Text {
                        text: "LRGEX Restore";
                        font-size: 20px; font-weight: 900; color: #b3b3b3;
                        horizontal-alignment: center;
                    }

                    Text {
                        text: "v" + root.app-version;
                        font-size: 12px; color: #888;
                        horizontal-alignment: center;
                    }

                    Text {
                        text: "Cloud-agnostic folder backup\nwith snapshot versioning\nand auto-restore.";
                        font-size: 11px; color: #aaa;
                        horizontal-alignment: center;
                    }

                    Rectangle { height: 1px; background: #333; }

                    Text {
                        text: "\u{a9} LRGEX. All rights reserved.";
                        font-size: 10px; color: #666;
                        horizontal-alignment: center;
                    }

                    HorizontalLayout {
                        alignment: center;
                        Rectangle {
                            width: 80px; height: 28px;
                            background: aboutok.has-hover ? #d89554 : #cb803c;
                            border-radius: 4px;
                            Text { text: "OK"; color: white; horizontal-alignment: center; vertical-alignment: center; font-weight: 700; }
                            aboutok := TouchArea { clicked => { root.about-visible = false; } }
                        }
                    }
                }
            }
        }
    }
}
use slint::VecModel;
use slint::Model;

fn fmt_dur(secs: f64) -> String {
    let s = secs as u64;
    if s >= 60 { format!("{}m {}s", s / 60, s % 60) } else { format!("{}s", s) }
}

/// Native Windows Yes/No confirmation dialog with **No** as the default button
/// (`MB_DEFBUTTON2`) so pressing Enter never accidentally starts a new list.
fn confirm_start_new_list() -> bool {
    // A list of a newer app is not damaged, so there is nothing to ask
    if config::list_is_newer() {
        show_unread_list_dialog();
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "user32")]
        extern "system" {
            fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, utype: u32) -> i32;
        }
        const MB_YESNO: u32 = 0x0000_0004;
        const MB_ICONWARNING: u32 = 0x0000_0030;
        const MB_DEFBUTTON2: u32 = 0x0000_0100;
        const MB_TOPMOST: u32 = 0x0004_0000;
        const IDYES: i32 = 6;
        let text = "Your folder list can't be read right now. Starting a new list will keep the unreadable file under a dated name and start fresh with only the folder you are adding.\n\nStart a new folder list?";
        let caption = "Start New Folder List?";
        let t: Vec<u16> = std::ffi::OsStr::new(text).encode_wide().chain(std::iter::once(0)).collect();
        let c: Vec<u16> = std::ffi::OsStr::new(caption).encode_wide().chain(std::iter::once(0)).collect();
        unsafe {
            MessageBoxW(
                0,
                t.as_ptr(),
                c.as_ptr(),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_TOPMOST,
            ) == IDYES
        }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn show_unread_list_dialog() {
    rfd::MessageDialog::new()
        .set_title("Folder List Unreadable")
        .set_description(config::unread_msg())
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

/// Shared add-folder prompt & config-add step used by both Browse and Backup Folder.
/// In normal use (`!unread`) calls `ops::add_folder_config`; in the unread state asks
/// "Start a new folder list?" (default No) and calls `ops::start_new_list_and_add_folder`.
/// Returns `None` if cancelled by the user.
fn prompt_and_add_folder(
    path: &str,
    unread: bool,
    ar_title: &str,
    ar_prompt: &str,
) -> Option<Result<ops::AddConfigOutcome, String>> {
    if unread && !confirm_start_new_list() {
        return None;
    }
    let ar = rfd::MessageDialog::new()
        .set_title(ar_title)
        .set_description(ar_prompt)
        .set_buttons(rfd::MessageButtons::YesNo)
        .show()
        == rfd::MessageDialogResult::Yes;
    let res = if unread {
        ops::start_new_list_and_add_folder(path, ar, false)
    } else {
        ops::add_folder_config(path, ar, false)
    };
    Some(res)
}

use crate::{config, sync, health, synclog, ops};

pub fn run() -> Option<std::path::PathBuf> {
    config::migrate_to_data_dir();

    // First-run: relocate to home folder if needed
    if !config::is_home() {
        let mut moved_from: Option<std::path::PathBuf> = None;
        // Check if already installed elsewhere
        if health::task_exists() || config::canonical_home().is_some() {
            let existing = config::canonical_home();
            // If the old home's exe still exists → legit other install, refuse.
            // If it's GONE (folder moved/deleted) → auto re-home here (no trap).
            let old_exe = existing.as_ref().map(|h| h.join("LRGEXRestore.exe"));
            let old_still_there = old_exe.as_ref().map(|e| e.exists()).unwrap_or(false);
            if old_still_there {
                let existing_str = existing
                    .map(|h| h.to_string_lossy().to_string())
                    .unwrap_or_else(|| "an unknown location".to_string());
                rfd::MessageDialog::new()
                    .set_title("Already Installed")
                    .set_description(&format!("LRGEX Restore is already installed at:\n{}\n\nOpen it from there.\n\nTo move: Tools -> Unlink from Windows first, then run this exe again.", existing_str))
                    .set_buttons(rfd::MessageButtons::Ok)
                    .show();
                return None;
            } else {
                moved_from = existing;
                // Old home is gone — clean up ALL stale references (full cascade):
                use std::os::windows::process::CommandExt;
                // 1. Registry canonical home
                config::clear_canonical_home();
                // 2. Scheduled task (points to dead exe path)
                let _ = std::process::Command::new("schtasks.exe")
                    .args(["/Delete", "/TN", "LRGEX-Restore-Rust", "/F"])
                    .creation_flags(0x08000000u32)
                    .output();
                // 3. Right-click context menu (points to dead exe path)
                let _ = std::process::Command::new("reg.exe")
                    .args(["delete", r"HKCU\Software\Classes\Directory\shell\LRGEXRestore", "/f"])
                    .creation_flags(0x08000000u32)
                    .output();
                // Fall through to setup_home() → re-homes here.
                // New exe on next launch registers fresh task (register_sync_task at line ~708).
            }
        }
        return setup_home(moved_from);
    }

    // Starting the exe directly inside a backup folder:
    // - When not connected yet, connects through the ONE shared connect_home path.
    // - When already connected to this exact folder (e.g. first start after a 1.7.5
    //   update), stamps `.lrgex/home-id` and `connected-home-id` without creating a list.
    let already_this_home = config::canonical_home()
        .map(|c| config::same_path(&config::script_dir().to_string_lossy(), &c.to_string_lossy()))
        .unwrap_or(false);
    if config::canonical_home().is_none() || already_this_home {
        if let Err(err) = config::connect_home(&config::script_dir(), None) {
            rfd::MessageDialog::new()
                .set_title("Cannot Connect Backup Folder")
                .set_description(&format!("{}\n\nYour existing backups were not changed.", err))
                .set_buttons(rfd::MessageButtons::Ok)
                .show();
            return None;
        }
    }

    // Verify: this exe IS the canonical home exe
    if let Some(canonical) = config::canonical_home() {
        if !config::same_path(
            &config::script_dir().to_string_lossy(),
            &canonical.to_string_lossy(),
        ) {
            // Self-heal: if the old canonical home is GONE (folder moved),
            // re-register here via connect_home instead of trapping the user.
            let old_exe = canonical.join("LRGEXRestore.exe");
            if !old_exe.exists() {
                if let Err(err) = config::connect_home(&config::script_dir(), Some(&canonical)) {
                    rfd::MessageDialog::new()
                        .set_title("Cannot Connect Backup Folder")
                        .set_description(&format!("{}\n\nYour existing backups were not changed.", err))
                        .set_buttons(rfd::MessageButtons::Ok)
                        .show();
                    return None;
                }
                use std::os::windows::process::CommandExt;
                let _ = std::process::Command::new("schtasks.exe")
                    .args(["/Delete", "/TN", "LRGEX-Restore-Rust", "/F"])
                    .creation_flags(0x08000000u32)
                    .output();
                let _ = std::process::Command::new("reg.exe")
                    .args(["delete", r"HKCU\Software\Classes\Directory\shell\LRGEXRestore", "/f"])
                    .creation_flags(0x08000000u32)
                    .output();
            } else {
            rfd::MessageDialog::new()
                .set_title("Wrong Copy")
                .set_description(&format!("This is not the installed copy.\n\nThe real installation is at:\n{}", canonical.display()))
                .set_buttons(rfd::MessageButtons::Ok)
                .show();
            return None;
            }
        }
    }

    // After an update inside the app, or with the portable file, `lr` is not there yet.
    std::thread::spawn(|| crate::lr_path::ensure(&config::script_dir()));

    // Self-heal: register task using canonical home (never current_exe)
    let cfg0 = config::load_config();
    // v1.7.1: only register when MISSING — re-running `schtasks /Create /F`
    // on every launch was the recurring persistence write that kept triggering
    // Defender's behavior sensor (Behavior:Win32/Persistence.A!ml). The query
    // (task_exists) is a read and doesn't trip the sensor. Interval changes
    // re-register via the explicit settings dialog.
    if !cfg0.unread && !health::task_exists() {
        sync::register_sync_task(cfg0.sync_interval_minutes);
    }
    if !cfg0.unread {
        config::ensure_versions_setup();
    }

    let app = App::new().unwrap();
    app.set_app_version(env!("CARGO_PKG_VERSION").into());
    app.set_versions_saved_title(ops::SAVED_FOR_YOU_TITLE.into());
    app.set_versions_saved_hint(ops::SAVED_FOR_YOU_HINT.into());
    app.set_versions_older_title(ops::OLDER_VERSIONS_TITLE.into());

    // Track whether the unread-list dialog has been shown for the current occurrence.
    // Resets automatically when the folder list becomes readable again.
    let unread_notified = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    if cfg0.unread {
        unread_notified.store(true, std::sync::atomic::Ordering::Release);
        std::thread::spawn(show_unread_list_dialog);
    }

    // Initial state
    refresh_folders(&app);
    // Startup sweep on a worker thread so a large leftover `bak` after a crash
    // never blocks opening the window. Serialized by the pair lock so it cannot
    // race with a user-triggered sync/restore or a scheduled `-sync`.
    if !cfg0.unread {
        let sweep_w = app.as_weak();
        std::thread::spawn(move || {
            sync::sweep_orphaned_temps();
            if let Some(_lock) = sync::acquire_pair_lock(0) {
                let cfg = config::load_config();
                if !cfg.unread {
                    sync::sweep_orphaned_restore_dirs(&cfg);
                    let paths: Vec<String> =
                        cfg.junctions.iter().map(|j| j.source_path.clone()).collect();
                    drop(_lock);
                    spawn_refresh_before_restore_dots(sweep_w, paths);
                }
            }
        });
    }
    // Check still-grey folders once against the games list on a worker thread.
    // Any newly detected IsGame flag is persisted to config and picked up by the
    // 500ms config-fingerprint timer automatically.
    if !cfg0.unread {
        std::thread::spawn(ops::mark_known_game_folders);
    }
    let h = health::get_health();
    let bar_state: std::sync::Arc<std::sync::Mutex<TopBarState>> =
        std::sync::Arc::new(std::sync::Mutex::new(TopBarState::new(
            BarDisplay::from_health(&h),
            cfg0.unread,
        )));
    apply_bar(&app, &bar_state, std::time::Instant::now());
    update_rc_label(&app);

    // --- Browse ---
    // Runs on background thread to avoid rfd dialogs appearing behind Slint window
    {
        let w = app.as_weak();
        let bar = bar_state.clone();
        app.on_browse_clicked(move || {
            let a = match w.upgrade() { Some(a) => a, None => return };
            let current = a.get_source_text().to_string();
            let mut dialog = rfd::FileDialog::new();
            if !current.is_empty() && std::path::Path::new(&current).exists() {
                dialog = dialog.set_directory(&current);
            }
            // Folder picker must run on UI thread (Win32 requirement)
            if let Some(folder) = dialog.pick_folder() {
                let p = folder.to_string_lossy().to_string();
                let w = w.clone();
                let bar = bar.clone();
                // MessageDialog + config update on background thread (appears on top)
                std::thread::spawn(move || {
                    let live_cfg = config::load_config();
                    let already = !live_cfg.unread
                        && live_cfg
                            .junctions
                            .iter()
                            .any(|j| config::same_path(&j.source_path, &p));
                    if !already {
                        let leaf = ops::leaf_name(&p);
                        let prompt = format!("Add '{}' to sync list?\n\nEnable auto-restore?", leaf);
                        let Some(add_res) = prompt_and_add_folder(&p, live_cfg.unread, "Add Folder", &prompt) else {
                            return;
                        };
                        match add_res {
                            Ok(outcome) => {
                                let status = format!("Compressing {}...", outcome.name);
                                let busy = bar_backing_up(&outcome.name);
                                let bar_busy = bar.clone();
                                let _ = w.upgrade_in_event_loop(move |a| {
                                    a.set_operation_running(true);
                                    a.set_status_text(status.into());
                                    show_in_progress_bar_notice(&a, &bar_busy, busy);
                                });
                                let sync_res = ops::sync_one(&outcome.path, true);
                                let notice = bar_backup_result(
                                    &outcome.name,
                                    sync_res.as_ref().map_err(|e| e.as_str()),
                                );
                                let msg = match sync_res {
                                    Ok(r) => r.message,
                                    Err(e) => e,
                                };
                                let p_ui = outcome.path;
                                let w_done = w.clone();
                                let bar_done = bar.clone();
                                w.upgrade_in_event_loop(move |a| {
                                    a.set_source_text(p_ui.into());
                                    a.set_operation_running(false);
                                    a.set_status_text(msg.into());
                                    refresh_folders(&a);
                                    show_timed_bar_notice(&a, &w_done, &bar_done, notice);
                                }).ok();
                            }
                            Err(err) => {
                                let notice = bar_backup_result(&leaf, Err(&err));
                                let w_err = w.clone();
                                let bar_err = bar.clone();
                                let _ = w.upgrade_in_event_loop(move |a| {
                                    show_timed_bar_notice(&a, &w_err, &bar_err, notice);
                                });
                                rfd::MessageDialog::new()
                                    .set_title("Error")
                                    .set_description(&err)
                                    .set_buttons(rfd::MessageButtons::Ok)
                                    .show();
                            }
                        }
                    } else {
                        // Already in config — just update UI
                        w.upgrade_in_event_loop(move |a| {
                            a.set_source_text(p.into());
                            refresh_folders(&a);
                        }).ok();
                    }
                });
            }
        });
    }

    // --- Backup Folder ---
    {
        let w = app.as_weak();
        let bar = bar_state.clone();
        app.on_link_clicked(move || {
            let a = match w.upgrade() { Some(a) => a, None => return };
                let path = a.get_source_text().to_string();
                if path.is_empty() || !std::path::Path::new(&path).exists() {
                    a.set_status_text("Invalid source folder.".into());
                    return;
                }
                let cfg = config::load_config();
                // L2: normalized dedup (only when list is readable)
                if !cfg.unread && cfg.junctions.iter().any(|j| config::same_path(&j.source_path, &path)) {
                    let leaf_name = ops::leaf_name(&path);
                    a.set_status_text(format!("Compressing {}...", leaf_name).into());
                    a.set_operation_running(true);
                    show_in_progress_bar_notice(&a, &bar, bar_backing_up(&leaf_name));
                    let w2 = w.clone();
                    let bar2 = bar.clone();
                    std::thread::spawn(move || {
                        let sync_res = ops::sync_one(&path, true);
                        let notice = bar_backup_result(
                            &leaf_name,
                            sync_res.as_ref().map_err(|e| e.as_str()),
                        );
                        let msg = match sync_res {
                            Ok(r) => r.message,
                            Err(e) => e,
                        };
                        let w_done = w2.clone();
                        w2.upgrade_in_event_loop(move |a| {
                            a.set_operation_running(false);
                            a.set_status_text(msg.into());
                            show_timed_bar_notice(&a, &w_done, &bar2, notice);
                        }).ok();
                    });
                    return;
                }
                let leaf = ops::leaf_name(&path);
                let prompt = format!("Enable auto-restore for '{}'?", leaf);
                let unread = cfg.unread;
                let w3 = w.clone();
                let bar3 = bar.clone();
                // Run the dialog, config save (which may consult the games list), and
                // initial sync on a worker thread so the window is never blocked.
                std::thread::spawn(move || {
                    let Some(add_res) = prompt_and_add_folder(&path, unread, "Auto-Restore", &prompt) else {
                        return;
                    };
                    let outcome = match add_res {
                        Ok(o) => o,
                        Err(err) => {
                            let notice = bar_backup_result(&leaf, Err(&err));
                            let w_err = w3.clone();
                            let bar_err = bar3.clone();
                            let _ = w3.upgrade_in_event_loop(move |a| {
                                show_timed_bar_notice(&a, &w_err, &bar_err, notice);
                            });
                            rfd::MessageDialog::new()
                                .set_title("Error")
                                .set_description(&err)
                                .set_buttons(rfd::MessageButtons::Ok)
                                .show();
                            return;
                        }
                    };
                    let status = format!("Compressing {}...", outcome.name);
                    let busy = bar_backing_up(&outcome.name);
                    let bar_busy = bar3.clone();
                    let _ = w3.upgrade_in_event_loop(move |a| {
                        a.set_operation_running(true);
                        a.set_status_text(status.into());
                        show_in_progress_bar_notice(&a, &bar_busy, busy);
                    });
                    let sync_res = ops::sync_one(&outcome.path, true);
                    let notice = bar_backup_result(
                        &outcome.name,
                        sync_res.as_ref().map_err(|e| e.as_str()),
                    );
                    let msg = match sync_res {
                        Ok(r) => r.message,
                        Err(e) => e,
                    };
                    let w_done = w3.clone();
                    w3.upgrade_in_event_loop(move |a| {
                        refresh_folders(&a);
                        a.set_operation_running(false);
                        a.set_status_text(msg.into());
                        show_timed_bar_notice(&a, &w_done, &bar3, notice);
                    }).ok();
                });
        });
    }

    // --- Restore Saved ---
    {
        let w = app.as_weak();
        app.on_restore_clicked(move || {
            let count_cfg = config::load_config();
            if count_cfg.unread {
                show_unread_list_dialog();
                return;
            }
            if count_cfg.junctions.is_empty() { return; }

            let a = match w.upgrade() { Some(a) => a, None => return };

            // If a folder is selected, restore ONLY that one. Otherwise restore all.
            let selected = a.get_selected_index();
            let to_restore: Vec<String> = if selected >= 0 && (selected as usize) < count_cfg.junctions.len() {
                vec![count_cfg.junctions[selected as usize].source_path.clone()]
            } else {
                // No folder selected — confirm before restoring ALL
                let count = count_cfg.junctions.len();
                let confirm = rfd::MessageDialog::new()
                    .set_title("Restore All")
                    .set_description(&format!("No folder selected.\n\nRestore ALL {} folders?", count))
                    .set_buttons(rfd::MessageButtons::YesNo)
                    .show() == rfd::MessageDialogResult::Yes;
                if !confirm { return; }
                count_cfg.junctions.iter().map(|j| j.source_path.clone()).collect()
            };

            a.set_restore_msg("Preparing...".into());
            a.set_restore_visible(true);
            a.set_restore_done(false);
            let w2 = w.clone();
            std::thread::spawn(move || {
                let stop_hb = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let stop_hb2 = stop_hb.clone();
                let w3 = w2.clone();
                std::thread::spawn(move || {
                    while !stop_hb2.load(std::sync::atomic::Ordering::Relaxed) {
                        let p = crate::synclog::read_progress();
                        if !p.is_empty() {
                            let p2 = p.clone();
                            w3.upgrade_in_event_loop(move |a| {
                                if ops::should_apply_restore_progress(a.get_restore_done(), &p2) {
                                    a.set_restore_msg(p2.into());
                                }
                            }).ok();
                        }
                        std::thread::sleep(std::time::Duration::from_millis(500));
                    }
                });
                let report = ops::restore_targets_with_progress(&to_restore, |i, total, leaf| {
                    let prog = format!("Decompressing {} ({} of {})...", leaf, i + 1, total);
                    w2.upgrade_in_event_loop(move |a| { a.set_restore_msg(prog.into()); }).ok();
                });
                stop_hb.store(true, std::sync::atomic::Ordering::Relaxed);

                let (mut msg, failed) = if report.aborted {
                    let m = format!(
                        "RESTORE ABORTED — all {} folder(s) failed pre-check:\n\n{}",
                        report.precheck_skipped.len(),
                        report.precheck_skipped.iter()
                            .map(|s| format!("  {}: {}", s.name, s.reason))
                            .collect::<Vec<_>>()
                            .join("\n")
                    );
                    (m, true)
                } else if report.fail_count == 0 && report.precheck_skipped.is_empty() {
                    (format!("Restored {} folder(s).", report.ok_count), false)
                } else {
                    let total = report.results.len();
                    let mut m = format!("Restored {} of {}.", report.ok_count, total);
                    if !report.precheck_skipped.is_empty() {
                        let skipped = report.precheck_skipped.iter()
                            .map(|s| format!("{}: {}", s.name, s.reason))
                            .collect::<Vec<_>>()
                            .join("; ");
                        m.push_str(&format!("\n\nSkipped:\n{}", skipped));
                    }
                    let failed_list: Vec<String> = report.results.iter()
                        .filter(|r| !r.ok)
                        .map(|r| format!("{}: {}", r.name, r.message))
                        .collect();
                    if !failed_list.is_empty() {
                        m.push_str(&format!("\n\nFailed: {}", failed_list.join(", ")));
                    }
                    (m, report.fail_count > 0)
                };
                if report.total_kept_files > 0 {
                    msg.push_str("\n\n");
                    msg.push_str(&ops::format_kept_after_restore(report.total_kept_files));
                }
                w2.upgrade_in_event_loop(move |a| {
                    refresh_folders(&a);
                    a.set_restore_msg(msg.into());
                    a.set_restore_failed(failed);
                    a.set_restore_done(true);
                }).ok();
            });
        });
    }

    // --- Toggle Auto-Restore ---
    {
        let w = app.as_weak();
        let bar = bar_state.clone();
        app.on_toggle_clicked(move || {
            let a = match w.upgrade() { Some(a) => a, None => return };
                let cfg = config::load_config();
                if cfg.unread {
                    show_unread_list_dialog();
                    return;
                }
                let idx = a.get_selected_index();
                if idx < 0 {
                    rfd::MessageDialog::new()
                        .set_title("Toggle")
                        .set_description("Select a folder from the list first.")
                        .set_buttons(rfd::MessageButtons::Ok)
                        .show();
                    return;
                }
                let i = idx as usize;
                if i >= cfg.junctions.len() { return; }
                let source_path = cfg.junctions[i].source_path.clone();
                match ops::toggle_auto_restore(&source_path) {
                    Ok((resolved_path, ar)) => {
                        let name = ops::leaf_name(&resolved_path);
                        refresh_folders(&a);
                        a.set_status_text(format!("Auto-restore {}.", if ar { "ON" } else { "OFF" }).into());
                        a.set_selected_index(idx);
                        show_timed_bar_notice(&a, &w, &bar, bar_auto_restore_toggled(&name, ar));
                    }
                    Err(err) => {
                        rfd::MessageDialog::new()
                            .set_title("Error")
                            .set_description(&err)
                            .set_buttons(rfd::MessageButtons::Ok)
                            .show();
                    }
                }
        });
    }

    // --- Remove (button + Tools menu) ---
    {
        let w = app.as_weak();
        let bar = bar_state.clone();
        app.on_remove_clicked(move || {
            let a = match w.upgrade() { Some(a) => a, None => return };
            let cfg = config::load_config();
            if cfg.unread {
                show_unread_list_dialog();
                return;
            }
            let idx = a.get_selected_index();
            if idx < 0 {
                rfd::MessageDialog::new()
                    .set_title("Remove")
                    .set_description("Select a folder from the list first.")
                    .set_buttons(rfd::MessageButtons::Ok)
                    .show();
                return;
            }
            let i = idx as usize;
            if i >= cfg.junctions.len() { return; }
            let source_path = cfg.junctions[i].source_path.clone();
            let name = ops::leaf_name(&source_path);
            let confirm = rfd::MessageDialog::new()
                .set_title("Confirm Remove")
                .set_description(&format!("Remove '{}' from sync list?", name))
                .set_buttons(rfd::MessageButtons::YesNo)
                .show() == rfd::MessageDialogResult::Yes;
            if !confirm { return; }
            let (resolved_path, name, has_backup) = match ops::remove_folder_from_config(&source_path) {
                Ok(v) => v,
                Err(err) => {
                    rfd::MessageDialog::new()
                        .set_title("Error")
                        .set_description(&err)
                        .set_buttons(rfd::MessageButtons::Ok)
                        .show();
                    return;
                }
            };
            a.set_selected_index(-1);
            refresh_folders(&a);
            let removed_notice = bar_stopped_protecting(&name);
            show_timed_bar_notice(&a, &w, &bar, removed_notice.clone());

            if has_backup {
                let delete_backup = rfd::MessageDialog::new()
                    .set_title("Delete Backup?")
                    .set_description(&format!("'{}' removed from sync list.\n\nAlso delete the backup files?", name))
                    .set_buttons(rfd::MessageButtons::YesNo)
                    .show() == rfd::MessageDialogResult::Yes;
                if delete_backup {
                    let w2 = w.clone();
                    let bar2 = bar.clone();
                    std::thread::spawn(move || {
                        match ops::delete_folder_backup(&resolved_path, 10_000) {
                            Ok(_) => {
                                rfd::MessageDialog::new()
                                    .set_title("Done")
                                    .set_description(&format!("'{}' and its backup fully removed.", name))
                                    .set_buttons(rfd::MessageButtons::Ok)
                                    .show();
                                let w_done = w2.clone();
                                let _ = w2.upgrade_in_event_loop(move |a| {
                                    show_timed_bar_notice(&a, &w_done, &bar2, removed_notice);
                                });
                            }
                            Err(err) => {
                                let title = if err.contains("sync is running") { "Busy" } else { "Error" };
                                rfd::MessageDialog::new()
                                    .set_title(title)
                                    .set_description(&err)
                                    .set_buttons(rfd::MessageButtons::Ok)
                                    .show();
                            }
                        }
                    });
                } else {
                    rfd::MessageDialog::new()
                        .set_title("Removed")
                        .set_description(&format!("'{}' removed from sync list.\nBackup files kept.", name))
                        .set_buttons(rfd::MessageButtons::Ok)
                        .show();
                    show_timed_bar_notice(&a, &w, &bar, removed_notice);
                }
            } else {
                rfd::MessageDialog::new()
                    .set_title("Removed")
                    .set_description(&format!("'{}' removed from sync list.", name))
                    .set_buttons(rfd::MessageButtons::Ok)
                    .show();
                show_timed_bar_notice(&a, &w, &bar, removed_notice);
            }
        });
    }

    // --- View Sync Log ---
    app.on_log_clicked(|| {
        let log = synclog::read_tail(50);
        let display = if log.is_empty() { "No log entries yet.".to_string() } else { log };
        rfd::MessageDialog::new()
            .set_title("Sync Log (last 50 lines)")
            .set_description(&display)
            .set_buttons(rfd::MessageButtons::Ok)
            .show();
    });

    // --- Right-Click Sync Toggle ---
    {
        let w = app.as_weak();
        app.on_rightclick_clicked(move || {
            let enabled = is_rightclick_enabled();
            let new_state = !enabled;
            toggle_rightclick(new_state);
            let actually_enabled = is_rightclick_enabled();
            rfd::MessageDialog::new()
                .set_title("Right-Click Sync")
                .set_description(if actually_enabled {
                    "Right-click sync ENABLED. Right-click any folder to sync it."
                } else if new_state {
                    "FAILED to enable. Try running as Administrator."
                } else {
                    "Right-click sync removed."
                })
                .set_buttons(rfd::MessageButtons::Ok)
                .show();
            w.upgrade_in_event_loop(|a| { update_rc_label(&a); }).ok();
        });
    }

    // --- Junction Health Check ---
    app.on_health_clicked(|| {
        let report = ops::health_check();
        if report.config_unread {
            show_unread_list_dialog();
            return;
        }
        if report.total == 0 {
            rfd::MessageDialog::new()
                .set_title("Backup Health Check")
                .set_description("No folders configured yet.")
                .set_buttons(rfd::MessageButtons::Ok)
                .show();
            return;
        }
        let mut details = String::new();
        for item in &report.items {
            if item.waiting_for_move {
                let hours = item.waiting_hours.unwrap_or(0);
                let wait_str = if hours < 24 {
                    format!("{}h", hours)
                } else {
                    format!("{}d", hours / 24)
                };
                details.push_str(&format!(
                    "\n  {} \u{2014} \u{26a0} WAITING ({}) \u{2014} not backed up, cloud drive is locking the backup",
                    item.name, wait_str
                ));
            } else if item.has_backup {
                let size_mb = item.size_bytes as f64 / 1_048_576.0;
                let age_hours = item.age_hours.unwrap_or(999);
                let age_str = if age_hours < 24 {
                    format!("{}h ago", age_hours)
                } else {
                    format!("{}d ago", age_hours / 24)
                };
                let src_status = if item.source_exists { "source OK" } else { "source MISSING" };
                let stale = if item.stale { " \u{26a0} STALE" } else { "" };
                let problem = match &item.problem_reason {
                    Some(reason) => format!(" \u{2014} \u{26a0} {}", reason),
                    None => String::new(),
                };
                details.push_str(&format!(
                    "\n  {} \u{2014} {:.1} MB, {}, {}{}{}",
                    item.name, size_mb, age_str, src_status, stale, problem
                ));
            } else {
                let problem = match &item.problem_reason {
                    Some(reason) => format!(" \u{2014} \u{26a0} {}", reason),
                    None => String::new(),
                };
                details.push_str(&format!("\n  {} \u{2014} NO BACKUP{}", item.name, problem));
            }
        }
        rfd::MessageDialog::new()
            .set_title("Backup Health Check")
            .set_description(&format!("{} of {} folders backed up:{}", report.backed_up, report.total, details))
            .set_buttons(rfd::MessageButtons::Ok)
            .show();
    });

    // --- Export Configuration ---
    app.on_export_clicked(|| {
        if let Some(path) = rfd::FileDialog::new()
            .set_file_name("lrgex-restore-config.json")
            .add_filter("JSON", &["json"])
            .save_file()
        {
            match ops::export_config(&path) {
                Ok(_) => {
                    rfd::MessageDialog::new()
                        .set_title("Export Complete")
                        .set_description("Configuration exported successfully.")
                        .set_buttons(rfd::MessageButtons::Ok)
                        .show();
                }
                Err(err) => {
                    rfd::MessageDialog::new()
                        .set_title("Export Failed")
                        .set_description(&err)
                        .set_buttons(rfd::MessageButtons::Ok)
                        .show();
                }
            }
        }
    });

    // --- Import Configuration ---
    {
        let w = app.as_weak();
        app.on_import_clicked(move || {
            if let Some(path) = rfd::FileDialog::new()
                .add_filter("JSON", &["json"])
                .pick_file()
            {
                match ops::import_config(&path) {
                    Ok(_) => {
                        w.upgrade_in_event_loop(|a| { refresh_folders(&a); }).ok();
                        rfd::MessageDialog::new()
                            .set_title("Import Complete")
                            .set_description("Configuration imported successfully.")
                            .set_buttons(rfd::MessageButtons::Ok)
                            .show();
                    }
                    Err(err) => {
                        w.upgrade_in_event_loop(|a| { refresh_folders(&a); }).ok();
                        rfd::MessageDialog::new()
                            .set_title("Import Failed")
                            .set_description(&err)
                            .set_buttons(rfd::MessageButtons::Ok)
                            .show();
                    }
                }
            }
        });
    }

    // --- Repair Missing Folders (v1.7) — fallback when auto-heal can't find
    // the drive (reformatted/replaced): user picks the new location, we
    // update the junction AND re-key the backup so it follows.
    {
        let w = app.as_weak();
        app.on_repair_paths_clicked(move || {
            if w.upgrade().is_none() { return; }
            let cfg = config::load_config();
            if cfg.unread {
                show_unread_list_dialog();
                return;
            }
            let missing: Vec<String> = cfg.junctions.iter()
                // EXPANDED form — stored paths are contracted (%USERPROFILE%\...)
                // and would otherwise all be falsely flagged as missing.
                .filter(|j| !std::path::Path::new(&crate::pathutil::expand(&j.source_path)).exists())
                .map(|j| j.source_path.clone())
                .collect();
            if missing.is_empty() {
                rfd::MessageDialog::new()
                    .set_title("Repair Paths")
                    .set_description("All protected folders are reachable — nothing to repair.")
                    .set_buttons(rfd::MessageButtons::Ok)
                    .show();
                return;
            }
            let mut pending_repairs: Vec<(String, String)> = Vec::new();
            for old_path in missing {
                let confirm = rfd::MessageDialog::new()
                    .set_title("Repair Folder")
                    .set_description(&format!(
                        "This folder can't be found:\n{}\n\nWas its drive renamed? Pick its new location.",
                        old_path))
                    .set_buttons(rfd::MessageButtons::YesNo)
                    .show() == rfd::MessageDialogResult::Yes;
                if !confirm { continue; }
                if let Some(new_root) = rfd::FileDialog::new()
                    .set_title("Pick the folder's new location")
                    .pick_folder()
                {
                    let new_path = new_root.to_string_lossy().to_string();
                    if !new_path.is_empty() {
                        pending_repairs.push((old_path, new_path));
                    }
                }
            }
            if !pending_repairs.is_empty() {
                // Keep the pair-lock wait and re-key I/O OFF the UI thread.
                let w2 = w.clone();
                std::thread::spawn(move || {
                    let mut repaired = 0usize;
                    let mut errors: Vec<String> = Vec::new();
                    for (old_path, new_path) in pending_repairs {
                        match ops::repair_folder(&old_path, &new_path) {
                            Ok(_) => repaired += 1,
                            Err(err) => errors.push(err),
                        }
                    }
                    if repaired > 0 {
                        let _ = w2.upgrade_in_event_loop(|a| { refresh_folders(&a); });
                    }
                    if !errors.is_empty() {
                        rfd::MessageDialog::new().set_title("Error")
                            .set_description(&errors.join("\n\n"))
                            .set_buttons(rfd::MessageButtons::Ok).show();
                    }
                    if repaired > 0 {
                        rfd::MessageDialog::new().set_title("Repaired")
                            .set_description(&format!("Repaired {} folder(s). Backups follow automatically.", repaired))
                            .set_buttons(rfd::MessageButtons::Ok).show();
                    }
                });
            }
        });
    }

    // --- Find Game Saves (v1.6.0 → v1.7.2: checkbox selection) ---
    {
        let w = app.as_weak();
        app.on_find_games_clicked(move || {
            let w = w.clone();
            std::thread::spawn(move || {
                // Scan on a worker thread — bounded, read-only.
                let mut found = match ops::try_scan_games() {
                    Ok(f) => f,
                    Err(_) => {
                        show_unread_list_dialog();
                        return;
                    }
                };
                if found.is_empty() {
                    rfd::MessageDialog::new()
                        .set_title("Find Game Saves")
                        .set_description("No new game save locations found.\n\n(Scanned: Saved Games, Documents, AppData, ProgramData and the folders of your installed games. Already-protected folders are skipped.)")
                        .set_buttons(rfd::MessageButtons::Ok)
                        .show();
                    return;
                }
                let to_show = found.clone();
                let _ = w.upgrade_in_event_loop(move |a| {
                    a.set_findgames_all_checked(to_show.iter().all(|f| f.default_selected()));
                    let model = slint::VecModel::from_iter(to_show.into_iter().map(|f| {
                        let selected = f.default_selected();
                        GameSaveEntry {
                            name: f.name.into(),
                            path: f.protect_path.into(),
                            reason: f.reason.into(),
                            note: f.skip_reason.unwrap_or_default().into(),
                            selected,
                        }
                    }));
                    a.set_findgames_list(slint::ModelRc::new(model));
                    a.set_findgames_visible(true);
                });
                // The list is there at once, the sizes follow
                for (i, save) in found.iter_mut().enumerate() {
                    ops::measure_found_save(save);
                    let Some(bytes) = save.size_bytes else { continue };
                    let path = save.protect_path.clone();
                    let text = format!("{} • {}", save.reason, ops::format_bytes(bytes));
                    let _ = w.upgrade_in_event_loop(move |a| {
                        let list = a.get_findgames_list();
                        // The customer may have started a new search
                        if let Some(mut entry) = list.row_data(i).filter(|e| e.path == path.as_str()) {
                            entry.reason = text.into();
                            list.set_row_data(i, entry);
                        }
                    });
                }
            });
        });
    }

    // Find Game Saves: toggle individual checkbox
    {
        let w = app.as_weak();
        app.on_findgames_toggle(move |idx| {
            if let Some(a) = w.upgrade() {
                let list = a.get_findgames_list();
                let i = idx as usize;
                if (i as usize) < list.row_count() {
                    if let Some(mut entry) = list.row_data(i) {
                        entry.selected = !entry.selected;
                        list.set_row_data(i, entry);
                    }
                }
                let all = (0..list.row_count()).all(|i| list.row_data(i).map(|e| e.selected).unwrap_or(false));
                a.set_findgames_all_checked(all);
            }
        });
    }

    // Find Game Saves: toggle all
    {
        let w = app.as_weak();
        app.on_findgames_toggle_all(move |check| {
            if let Some(a) = w.upgrade() {
                let list = a.get_findgames_list();
                for i in 0..list.row_count() {
                    if let Some(mut entry) = list.row_data(i) {
                        entry.selected = check;
                        list.set_row_data(i, entry);
                    }
                }
                a.set_findgames_all_checked(check);
            }
        });
    }

    // Find Game Saves: cancel — just hide
    {
        let w = app.as_weak();
        app.on_findgames_cancel(move || {
            if let Some(a) = w.upgrade() {
                a.set_findgames_visible(false);
            }
        });
    }

    // Find Game Saves: confirm — add only SELECTED saves, backup on worker thread
    {
        let w = app.as_weak();
        let bar = bar_state.clone();
        app.on_findgames_confirm(move || {
            let a = match w.upgrade() { Some(a) => a, None => return };
            a.set_findgames_visible(false);
            // Collect selected paths on the UI thread (thin callback)
            let list = a.get_findgames_list();
            let selected: Vec<(String, String)> = (0..list.row_count())
                .filter_map(|i| list.row_data(i))
                .filter(|e| e.selected)
                .map(|e| (e.path.to_string(), e.reason.to_string()))
                .collect();
            if selected.is_empty() { return; }
            // Heavy work on a worker thread — reuses the add+backup loop
            let w2 = w.clone();
            let bar2 = bar.clone();
            std::thread::spawn(move || {
                let mut start_new = false;
                if config::load_config().unread {
                    if !confirm_start_new_list() {
                        return;
                    }
                    start_new = true;
                }
                let total = selected.len();
                let mut complete_ok = 0usize;
                let mut incomplete_ok = 0usize;
                let mut failed = 0usize;
                let mut attempted = 0usize;
                let mut single_outcome: Option<BarDisplay> = None;

                for (idx, (p, _reason)) in selected.iter().enumerate() {
                    let add_res = if start_new {
                        start_new = false;
                        ops::start_new_list_and_add_folder(p, true, true)
                    } else {
                        ops::add_folder_config(p, true, true)
                    };
                    match add_res {
                        Ok(outcome) if outcome.already_tracked => continue,
                        Ok(outcome) => {
                            attempted += 1;
                            let busy = bar_backing_up_many(&outcome.name, idx + 1, total);
                            let bar_busy = bar2.clone();
                            let _ = w2.upgrade_in_event_loop(move |a| {
                                show_in_progress_bar_notice(&a, &bar_busy, busy);
                            });
                            let sync_res = ops::sync_one_pair(&outcome.path, true, false);
                            single_outcome = Some(bar_backup_result(
                                &outcome.name,
                                sync_res.as_ref().map_err(|e| e.as_str()),
                            ));
                            match sync_res {
                                Ok(r) if r.outcome == "ok" && r.incomplete => incomplete_ok += 1,
                                Ok(r) if r.outcome == "ok" => complete_ok += 1,
                                _ => failed += 1,
                            }
                        }
                        Err(err) => {
                            attempted += 1;
                            failed += 1;
                            let leaf = ops::leaf_name(p);
                            single_outcome = Some(bar_backup_result(&leaf, Err(&err)));
                            let msg = if err.contains("Could not save") {
                                format!("Could not save config — '{}' NOT added", leaf)
                            } else {
                                err
                            };
                            let _ = w2.upgrade_in_event_loop(move |a| {
                                a.set_status_text(msg.into());
                            });
                        }
                    }
                }
                let added = complete_ok + incomplete_ok;
                // ALWAYS update health + status — never leave the lamp stuck amber
                let done_msg = if failed > 0 {
                    format!("Added {} folder(s), {} failed — check sync log", added, failed)
                } else {
                    format!("Added {} folder(s)", added)
                };
                let bar_notice = if attempted == 1 {
                    single_outcome
                } else if attempted > 1 {
                    Some(bar_batch_backup_result(complete_ok, incomplete_ok, failed))
                } else {
                    None
                };
                let w_done = w2.clone();
                let _ = w2.upgrade_in_event_loop(move |a| {
                    a.set_status_text(done_msg.into());
                    refresh_folders(&a);
                    if let Some(notice) = bar_notice {
                        show_timed_bar_notice(&a, &w_done, &bar2, notice);
                    }
                });
            });
        });
    }

    // --- Set Sync Interval ---
    {
        let w = app.as_weak();
        app.on_interval_clicked(move || {
            if let Some(a) = w.upgrade() {
                let cfg = config::load_config();
                if cfg.unread {
                    show_unread_list_dialog();
                    return;
                }
                a.set_input_title("Sync Interval".into());
                a.set_input_mode(0);
                a.set_input_prompt(format!("Current: {} min. Enter new interval (1+):", cfg.sync_interval_minutes).into());
                a.set_input_value(cfg.sync_interval_minutes.to_string().into());
                a.set_input_visible(true);
            }
        });
    }

    // --- Set Max Versions ---
    {
        let w = app.as_weak();
        app.on_maxversions_clicked(move || {
            if let Some(a) = w.upgrade() {
                let cfg = config::load_config();
                if cfg.unread {
                    show_unread_list_dialog();
                    return;
                }
                a.set_input_title("Max Versions".into());
                a.set_input_mode(1);
                a.set_input_prompt(format!("Current: {}. Enter new limit (1+):", cfg.max_versions).into());
                a.set_input_value(cfg.max_versions.to_string().into());
                a.set_input_visible(true);
            }
        });
    }

    // --- Manage Exclusions ---
    {
        let w = app.as_weak();
        app.on_exclusions_clicked(move || {
            if let Some(a) = w.upgrade() {
                let cfg = config::load_config();
                if cfg.unread {
                    show_unread_list_dialog();
                    return;
                }
                let current = cfg.excluded_names.join(", ");
                a.set_input_title("Manage Exclusions".into());
                a.set_input_mode(2);
                a.set_input_prompt("Enter names (comma-separated), or clear:".into());
                a.set_input_value(current.into());
                a.set_input_visible(true);
            }
        });
    }

    // --- Versions (per folder) ---
    // Shared state for version restore/preview (VersionInfo list + source)
    let version_state: std::rc::Rc<std::cell::RefCell<(Vec<ops::VersionInfo>, String)>> =
        std::rc::Rc::new(std::cell::RefCell::new((vec![], String::new())));

    // --- Versions button: populate list + show panel ---
    {
        let w = app.as_weak();
        let vs = version_state.clone();
        app.on_versions_clicked(move |idx| {
            let a = match w.upgrade() { Some(a) => a, None => return };
            let cfg = config::load_config();
            if cfg.unread {
                show_unread_list_dialog();
                return;
            }
            let i = idx as usize;
            if i >= cfg.junctions.len() { return; }
            let source = cfg.junctions[i].source_path.clone();
            let leaf = ops::leaf_name(&source);
            let snapshots = ops::list_versions_for_source(&source);

            if snapshots.is_empty() {
                rfd::MessageDialog::new()
                    .set_title("Versions")
                    .set_description("No versions saved for this folder yet.")
                    .set_buttons(rfd::MessageButtons::Ok)
                    .show();
                return;
            }

            // Populate Slint model
            populate_versions_ui(&a, &snapshots);
            *vs.borrow_mut() = (snapshots, source);

            a.set_versions_title(format!("Versions ({})", leaf).into());
            a.set_selected_version(-1);
            a.set_versions_visible(true);
        });
    }

    // --- Restore selected version ---
    {
        let w = app.as_weak();
        let vs = version_state.clone();
        app.on_restore_version(move || {
            let a = match w.upgrade() { Some(a) => a, None => return };
            let idx = a.get_selected_version();
            if idx < 0 {
                rfd::MessageDialog::new()
                    .set_title("Restore")
                    .set_description("Select a version first.")
                    .set_buttons(rfd::MessageButtons::Ok)
                    .show();
                return;
            }
            let (versions, source) = vs.borrow().clone();
            let i = idx as usize;
            if i >= versions.len() { return; }

            let confirm_desc = ops::format_restore_version_confirm(&versions[i]);
            let confirm = rfd::MessageDialog::new()
                .set_title("Confirm Restore")
                .set_description(confirm_desc)
                .set_buttons(rfd::MessageButtons::YesNo)
                .show() == rfd::MessageDialogResult::Yes;
            if !confirm { return; }

            let res = ops::restore_version_detailed(&source, &versions[i].id);
            a.set_versions_visible(false);
            refresh_folders(&a);
            match res {
                Ok(outcome) => {
                    let desc = if outcome.kept_count > 0 {
                        format!(
                            "Folder restored successfully.\n\n{}",
                            ops::format_kept_after_restore(outcome.kept_count)
                        )
                    } else {
                        "Folder restored successfully.".to_string()
                    };
                    rfd::MessageDialog::new()
                        .set_title("Restored")
                        .set_description(&desc)
                        .set_buttons(rfd::MessageButtons::Ok)
                        .show();
                }
                Err(msg) => {
                    rfd::MessageDialog::new()
                        .set_title("Restore Failed")
                        .set_description(&format!("Error: {}", msg))
                        .set_buttons(rfd::MessageButtons::Ok)
                        .show();
                }
            }
        });
    }

    // --- Delete selected saved entry (asks once; refuses normal versions) ---
    {
        let w = app.as_weak();
        let vs = version_state.clone();
        app.on_delete_version(move || {
            let a = match w.upgrade() { Some(a) => a, None => return };
            let idx = a.get_selected_version();
            if idx < 0 {
                rfd::MessageDialog::new()
                    .set_title("Delete")
                    .set_description(ops::DELETE_SELECT_SAVED_FIRST)
                    .set_buttons(rfd::MessageButtons::Ok)
                    .show();
                return;
            }
            let (versions, source) = vs.borrow().clone();
            let i = idx as usize;
            if i >= versions.len() { return; }
            if !versions[i].is_kept() {
                rfd::MessageDialog::new()
                    .set_title("Delete")
                    .set_description(ops::DELETE_ONLY_SAVED_ERR)
                    .set_buttons(rfd::MessageButtons::Ok)
                    .show();
                return;
            }
            let del_prompt = format!(
                "{}\n\n{}",
                ops::format_delete_kept_question(&versions[i]),
                versions[i].display
            );
            let confirm = rfd::MessageDialog::new()
                .set_title("Delete Saved Entry")
                .set_description(&del_prompt)
                .set_buttons(rfd::MessageButtons::YesNo)
                .show() == rfd::MessageDialogResult::Yes;
            if !confirm { return; }

            match ops::delete_before_restore(&source, &versions[i].id) {
                Ok(_) => {
                    let updated = ops::list_versions_for_source(&source);
                    let is_empty = updated.is_empty();
                    let ks = sync::kept_summary(&config::trash_path_for(&source));
                    set_cached_kept_dot(&source, ks);
                    populate_versions_ui(&a, &updated);
                    *vs.borrow_mut() = (updated, source);
                    a.set_selected_version(-1);
                    if is_empty {
                        a.set_versions_visible(false);
                    }
                    refresh_folders(&a);
                }
                Err(msg) => {
                    rfd::MessageDialog::new()
                        .set_title("Error")
                        .set_description(&msg)
                        .set_buttons(rfd::MessageButtons::Ok)
                        .show();
                }
            }
        });
    }

    // --- Preview version (extract to temp + open Explorer) ---
    {
        let w = app.as_weak();
        let vs = version_state.clone();
        app.on_preview_version(move || {
            let a = match w.upgrade() { Some(a) => a, None => return };
            let idx = a.get_selected_version();
            if idx < 0 {
                rfd::MessageDialog::new()
                    .set_title("Preview")
                    .set_description("Select a version first.")
                    .set_buttons(rfd::MessageButtons::Ok)
                    .show();
                return;
            }
            let (versions, source) = vs.borrow().clone();
            let i = idx as usize;
            if i >= versions.len() { return; }
            let snap_dir = versions[i].path.clone();

            // Find .tar.zst inside the snapshot directory
            let mut archive_path = None;
            if let Ok(entries) = std::fs::read_dir(&snap_dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.extension().map(|e| e == "zst").unwrap_or(false) {
                        archive_path = Some(p);
                        break;
                    }
                }
            }

            match archive_path {
                Some(path) => {
                    a.set_status_text("Checking archive...".into());
                    // Check for WinRAR or 7-Zip to browse in-place
                    let archiver = [
                        r"C:\Program Files\WinRAR\WinRAR.exe",
                        r"C:\Program Files (x86)\WinRAR\WinRAR.exe",
                        r"C:\Program Files\7-Zip\7zFM.exe",
                        r"C:\Program Files (x86)\7-Zip\7zFM.exe",
                    ].iter().map(std::path::PathBuf::from).find(|p| p.exists());
                    let w2 = w.clone();
                    std::thread::spawn(move || {
                        if let Some(app_path) = archiver {
                            match sync::verify_archive_readable(&path) {
                                Ok(()) => {
                                    let _ = std::process::Command::new(&app_path)
                                        .arg(&path)
                                        .spawn();
                                    w2.upgrade_in_event_loop(|a| {
                                        a.set_status_text("Opened in archiver.".into());
                                    }).ok();
                                }
                                Err(tech) => {
                                    synclog::write(&format!(
                                        "  [PREVIEW] DAMAGED ARCHIVE {} — {}",
                                        path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                                        tech
                                    ));
                                    let msg = sync::damaged_backup_message(&source, Some(&snap_dir));
                                    let msg_ui = msg.clone();
                                    w2.upgrade_in_event_loop(move |a| {
                                        a.set_status_text(msg_ui.into());
                                    }).ok();
                                    rfd::MessageDialog::new()
                                        .set_title("Preview")
                                        .set_description(&msg)
                                        .set_buttons(rfd::MessageButtons::Ok)
                                        .show();
                                }
                            }
                        } else {
                            // Fallback: extract to temp (verifying checksum to EOF) + open Explorer
                            let _ = w2.upgrade_in_event_loop(|a| {
                                a.set_status_text("Extracting preview...".into());
                            });
                            let preview_dir = std::env::temp_dir().join("lrgex-preview");
                            match sync::extract_archive_for_preview(&path, &preview_dir, &source, &snap_dir) {
                                Ok(()) => {
                                    let _ = std::process::Command::new("explorer.exe")
                                        .arg(&preview_dir)
                                        .spawn();
                                    w2.upgrade_in_event_loop(|a| {
                                        a.set_status_text("Preview opened in Explorer.".into());
                                    }).ok();
                                }
                                Err(msg) => {
                                    let msg_ui = msg.clone();
                                    w2.upgrade_in_event_loop(move |a| {
                                        a.set_status_text(msg_ui.into());
                                    }).ok();
                                    rfd::MessageDialog::new()
                                        .set_title("Preview")
                                        .set_description(&msg)
                                        .set_buttons(rfd::MessageButtons::Ok)
                                        .show();
                                }
                            }
                        }
                    });
                }
                None => {
                    rfd::MessageDialog::new()
                        .set_title("Preview")
                        .set_description("No archive found in this snapshot.")
                        .set_buttons(rfd::MessageButtons::Ok)
                        .show();
                }
            }
        });
    }

    // --- Close versions panel ---
    {
        let w = app.as_weak();
        app.on_close_versions(move || {
            if let Some(a) = w.upgrade() {
                a.set_versions_visible(false);
            }
        });
    }

    // --- Input dialog OK handler (routes by input-mode) ---
    {
        let w = app.as_weak();
        app.on_input_ok(move || {
            let a = match w.upgrade() { Some(a) => a, None => return };
            let val = a.get_input_value().to_string();
            let mode = a.get_input_mode();
            a.set_input_visible(false);

            match mode {
                0 => { // Sync Interval
                    if let Ok(mins) = val.trim().parse::<i32>() {
                        if (1..=44640).contains(&mins) {
                            std::thread::spawn(move || {
                                let desc = match ops::set_interval(mins, true) {
                                    Ok((m, true)) => format!("Set to {} minute(s).", m),
                                    Ok((_, false)) => "Failed to register the scheduled task — interval NOT applied.".into(),
                                    Err(err) => err,
                                };
                                rfd::MessageDialog::new()
                                    .set_title("Sync Interval")
                                    .set_description(&desc)
                                    .set_buttons(rfd::MessageButtons::Ok)
                                    .show();
                            });
                        } else {
                            rfd::MessageDialog::new().set_title("Invalid").set_description("Enter 1 to 44640 minutes (31 days max).").set_buttons(rfd::MessageButtons::Ok).show();
                        }
                    } else {
                        rfd::MessageDialog::new().set_title("Invalid").set_description("Enter a whole number.").set_buttons(rfd::MessageButtons::Ok).show();
                    }
                }
                1 => { // Max Versions
                    if let Ok(n) = val.trim().parse::<i32>() {
                        if n >= 1 {
                            match ops::set_max_versions(n) {
                                Ok(saved) => {
                                    rfd::MessageDialog::new()
                                        .set_title("Max Versions")
                                        .set_description(&format!("Will keep last {} version(s).", saved))
                                        .set_buttons(rfd::MessageButtons::Ok)
                                        .show();
                                }
                                Err(err) => {
                                    rfd::MessageDialog::new().set_title("Error").set_description(&err).set_buttons(rfd::MessageButtons::Ok).show();
                                }
                            }
                        } else {
                            rfd::MessageDialog::new().set_title("Invalid").set_description("Enter 1 or more.").set_buttons(rfd::MessageButtons::Ok).show();
                        }
                    } else {
                        rfd::MessageDialog::new().set_title("Invalid").set_description("Enter a whole number.").set_buttons(rfd::MessageButtons::Ok).show();
                    }
                }
                2 => { // Exclusions
                    let trimmed = val.trim();
                    let items: Vec<String> = if trimmed.is_empty() {
                        vec![]
                    } else {
                        trimmed.split(',').map(|s| s.to_string()).collect()
                    };
                    match ops::set_exclusions(items) {
                        Ok(cleaned) => {
                            let result = if cleaned.is_empty() { "(none)".to_string() } else { cleaned.join(", ") };
                            rfd::MessageDialog::new()
                                .set_title("Exclusions Updated")
                                .set_description(&format!("Exclusions: {}", result))
                                .set_buttons(rfd::MessageButtons::Ok)
                                .show();
                        }
                        Err(err) => {
                            rfd::MessageDialog::new().set_title("Error").set_description(&err).set_buttons(rfd::MessageButtons::Ok).show();
                        }
                    }
                }
                3 => { // Unlink from Windows
                    if val.trim().eq_ignore_ascii_case("yes") {
                        let _ = std::fs::remove_file(config::data_dir().join("home"));
                        let _ = std::fs::remove_file(config::script_dir().join(".lrgex-home"));
                        config::clear_canonical_home();
                        crate::notify::unregister_notification_registration();
                        crate::health::remove_pc_state_file();
                        let bat_path = std::env::temp_dir().join("lrgex-cleanup.bat");
                        let bat = "@echo off\r\nping 127.0.0.1 -n 3 > nul\r\nschtasks /Delete /TN \"LRGEX-Restore-Rust\" /F >nul 2>&1\r\nreg delete \"HKCU\\Software\\Classes\\Directory\\shell\\LRGEXRestore\" /f >nul 2>&1\r\nreg delete \"HKCU\\Software\\Classes\\AppUserModelId\\LRGEX.Restore\" /f >nul 2>&1\r\nreg delete \"HKCU\\Software\\Classes\\lrgex-restore\" /f >nul 2>&1\r\ndel \"%~f0\"\r\n";
                        let _ = std::fs::write(&bat_path, bat);
                        rfd::MessageDialog::new()
                            .set_title("Unlinked")
                            .set_description("Cleanup will finish in a moment.\n\nYou can now safely delete this folder.")
                            .set_buttons(rfd::MessageButtons::Ok)
                            .show();
                        let _ = std::process::Command::new("cmd.exe")
                            .args(["/c", bat_path.to_str().unwrap_or("")])
                            .creation_flags(0x08000000u32)
                            .spawn();
                        std::process::exit(0);
                    } else {
                        rfd::MessageDialog::new().set_title("Unlink").set_description("Cancelled.").set_buttons(rfd::MessageButtons::Ok).show();
                    }
                }
                _ => {}
            }
        });
    }

    // --- Input dialog Cancel handler ---
    {
        let w = app.as_weak();
        app.on_input_cancel(move || {
            if let Some(a) = w.upgrade() {
                a.set_input_visible(false);
            }
        });
    }

    // Live progress: 500ms heartbeat with spinner + liveness + folder-list refresh.
    let progress_timer = slint::Timer::default();
    {
        let w = app.as_weak();
        let bar = bar_state.clone();
        let unread_notified_tick = unread_notified.clone();
        // v1.6.1 self-heal state: (heal_tried, heal_running) — one attempt per launch.
        let heal_state = std::sync::Arc::new(std::sync::Mutex::new((false, false)));
        let mut last_cfg_state: Option<(bool, u64)> =
            Some((cfg0.unread, config::config_state_fingerprint(&cfg0)));
        let mut spin: usize = 0;
        progress_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(500), move || {
            let Some(a) = w.upgrade() else { return };

            // Folder-list refresh & automatic unread-state recovery (no restart needed).
            // Lightweight read-only peek avoids triggering healing or mtime loops.
            let state = config::peek_config_state();
            if Some(state) != last_cfg_state {
                let was_unread = last_cfg_state.map(|s| s.0).unwrap_or(false);
                last_cfg_state = Some(state);
                refresh_folders(&a);
                if state.0 {
                    if let Ok(mut b) = bar.lock() {
                        b.set_unread(true);
                    }
                    if !unread_notified_tick.swap(true, std::sync::atomic::Ordering::AcqRel) {
                        std::thread::spawn(show_unread_list_dialog);
                    }
                } else if was_unread {
                    // File became readable again (or user imported / started a new list):
                    // reset notification latch and refresh health immediately without restart.
                    unread_notified_tick.store(false, std::sync::atomic::Ordering::Release);
                    if let Ok(mut b) = bar.lock() {
                        b.set_unread(false);
                    }
                    spawn_health_refresh(w.clone(), bar.clone());
                }
            }

            spin = (spin + 1) % 8;
            const FRAMES: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];

            let sync_display = match synclog::read_status() {
                Some(s) if s.phase < 3 => {
                    // Liveness: heartbeat stale AND pid gone => the sync process died.
                    // v1.6.1 SELF-HEAL: escalate, don't panic —
                    //   1st detection: quiet background resync, amber "Resuming…"
                    //   heal finished AND still dead: honest red with time+phase.
                    // One heal per app launch — a machine killing every sync
                    // must not loop retries forever.
                    let now_u64 = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                    if now_u64.saturating_sub(s.heartbeat) > 15 && !synclog::is_our_pid(s.pid) {
                        use chrono::TimeZone;
                        let interrupted_at = chrono::Local
                            .timestamp_opt(s.heartbeat as i64, 0)
                            .single()
                            .map(|t| t.format("%H:%M").to_string())
                            .unwrap_or_else(|| "?".into());
                        let label = s.label.clone();
                        let (tried, running) = {
                            let st = heal_state.lock().unwrap();
                            (st.0, st.1)
                        };
                        if !tried && !running {
                            // KICK OFF the self-heal: full resync (sync_all_pairs
                            // writes fresh status on completion → banner clears).
                            let hs = heal_state.clone();
                            {
                                let mut st = hs.lock().unwrap();
                                st.0 = true; st.1 = true;
                            }
                            std::thread::spawn(move || {
                                crate::synclog::write("[SELF-HEAL] resuming interrupted sync");
                                crate::sync::sync_all_pairs();
                                let mut st = hs.lock().unwrap();
                                st.1 = false; // heal finished (success or not)
                            });
                            Some(BarDisplay::new(BarTone::Amber, "Resuming interrupted sync…"))
                        } else if running {
                            // Heal in flight — calm amber until it finishes.
                            Some(BarDisplay::new(BarTone::Amber, "Resuming interrupted sync…"))
                        } else {
                            // Heal already ran and the status is STILL dead → real problem.
                            Some(BarDisplay::new(
                                BarTone::Red,
                                format!(
                                    "Sync interrupted at {} ({}) — auto-resume failed. Run a backup or check the log.",
                                    interrupted_at, label
                                ),
                            ))
                        }
                    } else {
                        let pct = if s.bytes_total > 0 { s.bytes_done * 100 / s.bytes_total } else { 0 };
                        let text = match s.phase {
                            // v1.7.1: phase 0 shows %/MB/s/ETA when totals are known (the
                            // hash/checking phase pre-sets totals). The REAL walk phase has
                            // no totals yet — falls back to plain file count.
                            0 => {
                                if s.bytes_total > 0 {
                                    let pct = s.bytes_done * 100 / s.bytes_total;
                                    format!(
                                        "{} {} — {}%  ({}/{} MB, {:.0} MB/s, {}{})",
                                        FRAMES[spin], s.label, pct,
                                        s.bytes_done / 1_048_576, s.bytes_total / 1_048_576,
                                        s.bytes_done as f64 / 1_048_576.0 / s.elapsed,
                                        fmt_dur(s.elapsed),
                                        if s.eta > 0 { format!(", ~{} left", fmt_dur(s.eta as f64)) } else { String::new() }
                                    )
                                } else {
                                    format!("{} {} — {} files", FRAMES[spin], s.label, s.files_done)
                                }
                            }
                            2 => format!("{} Finalizing {}", FRAMES[spin], s.label),
                            _ => format!(
                                "{} {} — {}%  ({}/{} MB, {:.0} MB/s, {}{})",
                                FRAMES[spin], s.label, pct,
                                s.bytes_done / 1_048_576, s.bytes_total / 1_048_576,
                                s.bytes_done as f64 / 1_048_576.0 / s.elapsed,
                                fmt_dur(s.elapsed),
                                if s.eta > 0 { format!(", ~{} left", fmt_dur(s.eta as f64)) } else { String::new() }
                            ),
                        };
                        Some(BarDisplay::new(BarTone::Amber, text))
                    }
                }
                _ => None,
            };

            let now = std::time::Instant::now();
            let expired = if let Ok(mut b) = bar.lock() {
                b.set_sync_progress(sync_display);
                b.expire_if_due(now)
            } else {
                false
            };
            apply_bar(&a, &bar, now);
            if expired {
                spawn_health_refresh(w.clone(), bar.clone());
            }
        });
    }

    // Periodic full health refresh every 30 seconds
    let health_timer = slint::Timer::default();
    {
        let w = app.as_weak();
        let bar = bar_state.clone();
        health_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(30), move || {
            // L-4: get_health() spawns powershell.exe (0.3-1s) — doing that on the
            // UI thread stalls the event loop every 30s. Do the work on a thread,
            // post the result back via the event loop.
            spawn_health_refresh(w.clone(), bar.clone());

            // Migration check: only spawn thread if marker exists (cheap file check).
            // Zero threads in steady state.
            // run migration on a background thread. Mutex prevents races.
            // The user never needs to close/reopen — just restore + play.
            if crate::sync::migration_marker_exists() {
                let w_mig = w.clone();
                let bar_mig = bar.clone();
                std::thread::spawn(move || {
                    run_save_migration(&w_mig, &bar_mig);
                });
            } // end migration_marker_exists gate
        });
    }

    // Check for updates 2 seconds after launch (one-shot)
    let update_timer = slint::Timer::default();
    update_timer.start(slint::TimerMode::SingleShot, std::time::Duration::from_secs(2), || {
        crate::update::check_for_updates();
        crate::games_list::update_in_background();
    });

    // --- Unlink from Windows ---
    {
        let w = app.as_weak();
        app.on_uninstall_clicked(move || {
            if let Some(a) = w.upgrade() {
                a.set_input_title("Unlink from Windows".into());
                a.set_input_mode(3);
                a.set_input_prompt("Type 'yes' to confirm. Removes task + right-click + marker.\nBackups will NOT be deleted.".into());
                a.set_input_value("".into());
                a.set_input_visible(true);
            }
        });
    }

    // --- Restore OK (dismiss overlay) ---
    {
        let w = app.as_weak();
        app.on_restore_ok(move || {
            if let Some(a) = w.upgrade() {
                a.set_restore_visible(false);
                a.set_restore_done(false);
            }
        });
    }

    // Run all post-launch checks (migration, future checks, etc.)
    run_post_launch_checks(&app.as_weak(), &bar_state);

    // Close guard: warn user if compression or restore is running
    let w_close = app.as_weak();
    app.window().on_close_requested(move || {
        let running = w_close.upgrade()
            .map(|a| a.get_operation_running() || a.get_restore_visible())
            .unwrap_or(false);
        if running {
            let what = if w_close.upgrade().map(|a| a.get_restore_visible()).unwrap_or(false) { "A restore" } else { "A backup" };
            let confirm = rfd::MessageDialog::new()
                .set_title("Operation in Progress")
                .set_description(&format!("{} is still running.\n\nClosing now will ABORT it.\n\nClose anyway?", what))
                .set_buttons(rfd::MessageButtons::YesNo)
                .show() == rfd::MessageDialogResult::Yes;
            if !confirm {
                return slint::CloseRequestResponse::KeepWindowShown;
            }
        }
        slint::CloseRequestResponse::HideWindow
    });

    // Disable maximize/resize — app looks bad maximized

    app.run().unwrap();

    // v1.7.1: user closed the window — FORCE-EXIT. Without this, the process
    // lingers invisibly because spawned threads (self-heal sync, heartbeats)
    // keep it alive, eating CPU with no window. Backups are safe: temp+rename
    // protection means a killed sync never corrupts anything.
    std::process::exit(0);
}

// ==================== POST-LAUNCH CHECKS ====================
// Orchestrator: runs all checks 3s after GUI launch on a background thread.
//
// HOW TO ADD A NEW CHECK:
//   1. Write a function: fn run_my_check(w: &slint::Weak<App>) { ... }
//   2. Add it to the list in run_post_launch_checks() below.
//   3. Each check is panic-isolated — one failing check won't kill the others.
//   4. If a check is slow (network, heavy I/O), spawn its OWN thread inside it
//      so it doesn't block checks after it.
//
fn run_post_launch_checks(
    weak: &slint::Weak<App>,
    bar: &std::sync::Arc<std::sync::Mutex<TopBarState>>,
) {
    let w = weak.clone();
    let bar = bar.clone();
    std::thread::spawn(move || {
        // Let the UI settle before doing any work
        std::thread::sleep(std::time::Duration::from_secs(3));

        // Each check is wrapped in catch_unwind so a panic in one
        // doesn't silently disable the rest.
        use std::panic::{self, AssertUnwindSafe};

        // --- Current checks ---
        let _ = panic::catch_unwind(AssertUnwindSafe(|| { run_save_migration(&w, &bar); }));

        // --- Future checks go here ---
        // let _ = panic::catch_unwind(AssertUnwindSafe(|| { run_update_check(&w); }));
        // let _ = panic::catch_unwind(AssertUnwindSafe(|| { run_cleanup_check(&w); }));
    });
}

/// Check 1: Game save-ID migration.
/// Only fires if restore happened recently (marker file exists).
/// Migrates saves from old numeric ID folders to new empty ones.
/// Non-destructive: never overwrites, never deletes.
fn run_save_migration(
    w: &slint::Weak<App>,
    bar: &std::sync::Arc<std::sync::Mutex<TopBarState>>,
) {
    let migrations = crate::sync::run_migration_check();
    if migrations.is_empty() { return; }

    // Only show completed moves in the health bar (never REFUSED or Failed).
    if let Some(msg) = migrations.iter().find_map(crate::sync::MigrationOutcome::moved_message) {
        let notice = BarDisplay::new(BarTone::Green, msg.trim());
        let w_done = w.clone();
        let bar_done = bar.clone();
        let _ = w.upgrade_in_event_loop(move |a| {
            show_timed_bar_notice(&a, &w_done, &bar_done, notice);
        });
    }
}


/// Base64-encode UTF-16LE bytes (for PowerShell -EncodedCommand).
/// Avoids all quoting issues when paths contain spaces/unicode/apostrophes.
fn base64_utf16le(data: &[u8]) -> String {
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 { out.push(B64[(n >> 6) as usize & 63] as char); } else { out.push('='); }
        if chunk.len() > 2 { out.push(B64[n as usize & 63] as char); } else { out.push('='); }
    }
    out
}

fn setup_home(moved_from: Option<std::path::PathBuf>) -> Option<std::path::PathBuf> {
    rfd::MessageDialog::new()
        .set_title("First Run Setup")
        .set_description("Pick the folder where LRGEX Restore will live.

Everything — the app, your backups, and settings — will be placed inside ONE folder.

RECOMMENDED: a folder inside a cloud service (OneDrive, Google Drive, etc.) so your backups survive a PC format.")
        .set_buttons(rfd::MessageButtons::Ok)
        .show();

    let mut current_pick = rfd::FileDialog::new()
        .set_title("Select destination folder")
        .pick_folder();
    let mut is_custom_pick = false;

    let (home, reconnected) = loop {
        let Some(picked) = current_pick else {
            return None;
        };

        // 1. Direct hit or LRGEX-Restore subfolder: connect immediately without asking.
        if let Some(existing) = ops::detect_existing_home(&picked) {
            break (existing, true);
        }

        // 2. Search up to 3 levels below `picked` for existing homes with any name.
        let found = ops::find_existing_homes_below(&picked);
        if found.len() == 1 {
            let candidate = &found[0];
            let use_found = rfd::MessageDialog::new()
                .set_title("Found your backup folder")
                .set_description(&format!(
                    "Found your backup folder:\n{}\n\nUse it?",
                    candidate.display()
                ))
                .set_buttons(rfd::MessageButtons::YesNo)
                .show()
                == rfd::MessageDialogResult::Yes;
            if use_found {
                break (candidate.clone(), true);
            }
        } else if found.len() > 1 {
            let list = found
                .iter()
                .map(|p| format!("• {}", p.display()))
                .collect::<Vec<_>>()
                .join("\n");
            rfd::MessageDialog::new()
                .set_title("Multiple backup folders found")
                .set_description(&format!(
                    "More than one backup folder was found inside:\n{}\n\n{}\n\nPlease pick the right one.",
                    picked.display(),
                    list
                ))
                .set_buttons(rfd::MessageButtons::Ok)
                .show();
            current_pick = rfd::FileDialog::new()
                .set_title("Pick your backup folder")
                .set_directory(&picked)
                .pick_folder();
            continue;
        }

        // After CANCEL, the user already chose their custom-named folder — use it directly.
        if is_custom_pick {
            break (picked, false);
        }

        // v1.7.1: ask HOW to use the picked folder.
        // Yes    = create a dedicated "LRGEX-Restore" subfolder (clean isolation)
        // No     = use the folder directly (scaffold in its root)
        // Cancel = user wants a CUSTOM name: they create+pick the folder themselves
        let choice = rfd::MessageDialog::new()
            .set_title("How to use this folder?")
            .set_description(&format!(
                "You picked:\n{}\n\nYES — Create a dedicated 'LRGEX-Restore' subfolder here (recommended: everything stays isolated in one place).\n\nNO — Use this folder directly. The app, backups, and settings will be created in its root, alongside anything already inside it.\n\nCANCEL — Use a differently-named folder: create it yourself, then pick it.",
                picked.display()))
            .set_buttons(rfd::MessageButtons::YesNoCancel)
            .show();

        match choice {
            rfd::MessageDialogResult::Yes => break (picked.join("LRGEX-Restore"), false),
            rfd::MessageDialogResult::No => break (picked, false),
            _ => {
                // Custom name: user creates the folder, picks it (runs the same home checks)
                current_pick = rfd::FileDialog::new()
                    .set_title("Pick your folder (create it first if needed)")
                    .pick_folder();
                is_custom_pick = true;
            }
        }
    };

    if let Ok(exe) = std::env::current_exe() {
            let dest = home.join("LRGEXRestore.exe");
            let home_existed = home.exists();

            if let Err(e) = std::fs::create_dir_all(&home) {
                rfd::MessageDialog::new()
                    .set_title("Setup Failed")
                    .set_description(&format!(
                        "Could not create backup folder '{}': {}\n\nNothing was changed.",
                        home.display(),
                        e
                    ))
                    .set_buttons(rfd::MessageButtons::Ok)
                    .show();
                return None;
            }

            // Use the same version check and atomic copy as `lr init`: never replace
            // a newer (or equal-version) exe in the home, and change nothing on failure.
            if ops::should_copy_exe(&exe, &dest) {
                match ops::copy_exe_atomic(&exe, &dest) {
                    Ok(prev_bak) => {
                        if let Some(bak) = prev_bak {
                            let _ = std::fs::remove_file(bak);
                        }
                    }
                    Err(err) => {
                        if !home_existed {
                            let _ = std::fs::remove_dir(&home);
                        }
                        rfd::MessageDialog::new()
                            .set_title("Setup Failed")
                            .set_description(&format!("{}\n\nNothing was changed.", err))
                            .set_buttons(rfd::MessageButtons::Ok)
                            .show();
                        return None;
                    }
                }
            }

            let lrgex_dir = home.join(".lrgex");
            let _ = std::fs::create_dir_all(&lrgex_dir);
            let marker_path = lrgex_dir.join("home");
            if !config::file_present_or_blocked(&marker_path) {
                let _ = std::fs::write(&marker_path, "LRGEX Restore Home");
            }

            // Create a default folder list ONLY for a genuinely new empty home —
            // never touch an existing home's list, copy, backups, or settings.
            let cfg_path = lrgex_dir.join("junction-config.json");
            let bak_path = lrgex_dir.join("junction-config.json.bak");
            if !reconnected
                && !config::file_present_or_blocked(&cfg_path)
                && !config::file_present_or_blocked(&bak_path)
                && !config::home_has_backups(&home)
            {
                if let Ok(data) = serde_json::to_string_pretty(&config::Config::default()) {
                    let _ = std::fs::write(&cfg_path, data);
                }
            }

            // Connect home via the ONE shared path (writes per-PC old-backups list
            // before setting HomePath; refuses to proceed if the list cannot be written).
            if let Err(err) = config::connect_home(&home, moved_from.as_deref()) {
                rfd::MessageDialog::new()
                    .set_title("Setup Failed")
                    .set_description(&err)
                    .set_buttons(rfd::MessageButtons::Ok)
                    .show();
                return None;
            }

            // Clean up any stray .lrgex created in the ORIGINAL location (Desktop/Downloads),
            // using case-insensitive path comparison and never deleting any real home.
            let orig_dir = config::script_dir();
            let orig_lrgex = orig_dir.join(".lrgex");
            if !config::same_path(&orig_lrgex.to_string_lossy(), &lrgex_dir.to_string_lossy())
                && !ops::is_existing_home(&orig_dir)
            {
                let _ = std::fs::remove_dir_all(&orig_lrgex);
            }

            // Enable right-click directly in the registry instead of writing a
            // transient `enable-rc` file into the backup home folder.
            if !is_rightclick_enabled() {
                let _ = ops::set_rightclick_enabled(true, Some(&dest));
            }

            let is_inno = config::is_inno_install();

            // DESKTOP shortcut pointing at the CLOUD HOME exe — visible,
            // obvious, right in front of the user. For Inno installs, Inno
            // already placed LRGEX Restore.lnk on the Desktop + Start Menu
            // (and main.rs forwards it to the cloud home), so skip creating
            // a duplicate icon.
            if !is_inno {
                // Resolve the REAL Desktop via PowerShell (handles OneDrive
                // redirect — %USERPROFILE%\Desktop is wrong for redirected users)
                let desktop_result = std::process::Command::new("powershell.exe")
                    .args(["-NoProfile", "-Command", "[Environment]::GetFolderPath('Desktop')"])
                    .creation_flags(0x08000000u32)
                    .output();
                let desktop_dir = desktop_result
                    .ok()
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .filter(|s| !s.is_empty())
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| std::path::PathBuf::from("."));
                let shortcut_path = desktop_dir.join("LRGEX Restore.lnk");
                let target_str = dest.to_string_lossy().to_string();
                let home_str = home.to_string_lossy().to_string();
                // PowerShell -EncodedCommand: base64(UTF-16LE) — handles
                // spaces/unicode in transport. Apostrophes need '' doubling.
                let script = format!(
                    "$ws = New-Object -ComObject WScript.Shell; $lnk = $ws.CreateShortcut('{}'); $lnk.TargetPath = '{}'; $lnk.WorkingDirectory = '{}'; $lnk.Save()",
                    shortcut_path.to_string_lossy().replace("'", "''"),
                    target_str.replace("'", "''"),
                    home_str.replace("'", "''"),
                );
                let utf16: Vec<u8> = script.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
                let encoded = base64_utf16le(&utf16);
                let _ = std::process::Command::new("powershell.exe")
                    .args(["-NoProfile", "-EncodedCommand", &encoded])
                    .creation_flags(0x08000000u32)
                    .output();
            }

            // Tell the user where to find the app.
            let is_winget = exe.display().to_string().to_lowercase().contains("microsoft\\winget\\packages");
            let cleanup_msg = if is_winget {
                "\n\nThis copy was installed by winget — you can remove it with:\nwinget uninstall LRGEX.Restore".to_string()
            } else {
                format!("\n\nYou can delete this copy ({}).", exe.display())
            };
            let setup_desc = if reconnected {
                if is_inno {
                    format!(
                        "Existing backup folder found and connected:\n{}\n\nUse the Desktop or Start Menu shortcut to launch it anytime.",
                        home.display()
                    )
                } else {
                    format!(
                        "Existing backup folder found and connected:\n{}\n\nA desktop shortcut has been created — double-click it to launch.{}",
                        home.display(),
                        cleanup_msg
                    )
                }
            } else if is_inno {
                format!(
                    "LRGEX Restore is now configured at:\n{}\n\nUse the Desktop or Start Menu shortcut to launch it anytime.",
                    home.display()
                )
            } else {
                format!(
                    "LRGEX Restore is now installed at:\n{}\n\nA desktop shortcut has been created — double-click it to launch.{}",
                    home.display(),
                    cleanup_msg
                )
            };

            rfd::MessageDialog::new()
                .set_title("Setup Complete")
                .set_description(&setup_desc)
                .set_buttons(rfd::MessageButtons::Ok)
                .show();

            return Some(dest);
    }
    None
}

fn kept_dot_cache() -> &'static std::sync::Mutex<std::collections::HashMap<String, sync::KeptSummary>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, sync::KeptSummary>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn dot_cache_key(path: &str) -> String {
    crate::pathutil::expand(path).to_lowercase()
}

fn populate_versions_ui(a: &App, snapshots: &[ops::VersionInfo]) {
    let saved: Vec<VersionEntry> = snapshots
        .iter()
        .filter(|v| v.is_kept())
        .map(|v| VersionEntry {
            display: v.display.clone().into(),
            is_kept: true,
        })
        .collect();
    let older: Vec<VersionEntry> = snapshots
        .iter()
        .filter(|v| !v.is_kept())
        .map(|v| VersionEntry {
            display: v.display.clone().into(),
            is_kept: false,
        })
        .collect();
    let all_model = slint::VecModel::from_iter(snapshots.iter().map(|v| VersionEntry {
        display: v.display.clone().into(),
        is_kept: v.is_kept(),
    }));
    a.set_versions_has_before_restore(!saved.is_empty());
    a.set_versions_saved_count(saved.len() as i32);
    a.set_versions_saved_list(slint::ModelRc::new(slint::VecModel::from(saved)));
    a.set_versions_older_list(slint::ModelRc::new(slint::VecModel::from(older)));
    a.set_versions_list(slint::ModelRc::new(all_model));
}

fn set_cached_kept_dot(path: &str, ks: sync::KeptSummary) {
    if let Ok(mut map) = kept_dot_cache().lock() {
        map.insert(dot_cache_key(path), ks);
    }
}

struct PendingRefreshQueue<T> {
    running: bool,
    pending: Option<T>,
}

impl<T> PendingRefreshQueue<T> {
    fn new() -> Self {
        Self {
            running: false,
            pending: None,
        }
    }

    fn request(&mut self, item: T) -> Option<T> {
        if self.running {
            self.pending = Some(item);
            None
        } else {
            self.running = true;
            Some(item)
        }
    }

    fn take_next_or_finish(&mut self) -> Option<T> {
        if let Some(next) = self.pending.take() {
            Some(next)
        } else {
            self.running = false;
            None
        }
    }
}

fn dot_refresh_queue() -> &'static std::sync::Mutex<PendingRefreshQueue<(slint::Weak<App>, Vec<String>)>> {
    static QUEUE: std::sync::OnceLock<
        std::sync::Mutex<PendingRefreshQueue<(slint::Weak<App>, Vec<String>)>>,
    > = std::sync::OnceLock::new();
    QUEUE.get_or_init(|| std::sync::Mutex::new(PendingRefreshQueue::new()))
}

/// Refresh the orange kept-entry dots (`Before restore` and `From before this Windows`)
/// on a background worker thread so the GUI thread never blocks waiting on the cloud
/// drive's `_versions` folder. If another refresh is requested while one is running,
/// remember the latest request and run once more as soon as the active pass finishes.
fn spawn_refresh_before_restore_dots(w: slint::Weak<App>, paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    let first = {
        let Ok(mut q) = dot_refresh_queue().lock() else {
            return;
        };
        q.request((w, paths))
    };
    let Some((mut cur_w, mut cur_paths)) = first else {
        return;
    };
    std::thread::spawn(move || {
        loop {
            let summaries = ops::kept_summaries(&cur_paths);
            if let Ok(mut map) = kept_dot_cache().lock() {
                for (p, ks) in &summaries {
                    map.insert(dot_cache_key(p), *ks);
                }
            }
            let updates: std::collections::HashMap<String, sync::KeptSummary> = summaries
                .into_iter()
                .map(|(p, ks)| (dot_cache_key(&p), ks))
                .collect();
            let _ = cur_w.upgrade_in_event_loop(move |a| {
                let model = a.get_folders();
                for i in 0..model.row_count() {
                    if let Some(mut entry) = model.row_data(i) {
                        let k = dot_cache_key(&entry.path.to_string());
                        if let Some(&ks) = updates.get(&k) {
                            let has_kept = ks.has_any();
                            let tooltip = ops::format_kept_hint(ks);
                            if entry.has_kept != has_kept || entry.kept_tooltip.as_str() != tooltip {
                                entry.has_kept = has_kept;
                                entry.kept_tooltip = tooltip.into();
                                model.set_row_data(i, entry);
                            }
                        }
                    }
                }
            });

            match dot_refresh_queue().lock() {
                Ok(mut q) => match q.take_next_or_finish() {
                    Some((next_w, next_paths)) => {
                        cur_w = next_w;
                        cur_paths = next_paths;
                    }
                    None => break,
                },
                Err(_) => break,
            }
        }
    });
}

fn refresh_folders(app: &App) {
    let folders = ops::list_folders_basic();
    let paths: Vec<String> = folders.iter().map(|f| f.path.clone()).collect();
    let cached = kept_dot_cache()
        .lock()
        .map(|m| m.clone())
        .unwrap_or_default();
    let model = VecModel::from_iter(folders.into_iter().map(|f| {
        let ks = cached.get(&dot_cache_key(&f.path)).copied().unwrap_or_default();
        FolderEntry {
            path: f.path.into(),
            name: f.name.into(),
            auto_restore: if f.auto_restore { "ON" } else { "OFF" }.into(),
            is_game: f.is_game,
            has_kept: ks.has_any(),
            kept_tooltip: ops::format_kept_hint(ks).into(),
        }
    }));
    app.set_folders(slint::ModelRc::new(model));
    spawn_refresh_before_restore_dots(app.as_weak(), paths);
}

fn update_rc_label(app: &App) {
    let enabled = is_rightclick_enabled();
    app.set_rc_label(
        if enabled { "Right-Click Sync: ON   (click to disable)" }
        else { "Right-Click Sync: OFF   (click to enable)" }
        .into()
    );
}

fn is_rightclick_enabled() -> bool {
    ops::is_rightclick_enabled()
}

fn toggle_rightclick(enable: bool) {
    let _ = ops::set_rightclick_enabled(enable, None);
}

// ==================== TOP STATUS BAR (SINGLE SOURCE OF TRUTH) ====================

const BAR_NOTICE_DURATION: std::time::Duration = std::time::Duration::from_secs(5);
const BAR_NAME_MAX_CHARS: usize = 28;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarTone {
    Green,
    Amber,
    Red,
}

impl BarTone {
    fn color(self) -> slint::Color {
        match self {
            BarTone::Green => slint::Color::from_rgb_u8(76, 175, 80),
            BarTone::Amber => slint::Color::from_rgb_u8(200, 140, 0),
            BarTone::Red => slint::Color::from_rgb_u8(200, 30, 30),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BarDisplay {
    text: String,
    tone: BarTone,
}

impl BarDisplay {
    fn new(tone: BarTone, text: impl Into<String>) -> Self {
        Self { text: text.into(), tone }
    }

    fn from_health(h: &health::HealthResult) -> Self {
        let text = if h.reason.is_empty() {
            h.label.clone()
        } else {
            format!("{} - {}", h.label, h.reason)
        };
        let tone = match h.status.as_str() {
            "GREEN" => BarTone::Green,
            "AMBER" => BarTone::Amber,
            _ => BarTone::Red,
        };
        Self { text, tone }
    }

    fn padded_text(&self) -> slint::SharedString {
        format!(" {} ", self.text).into()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BarNotice {
    InProgress(BarDisplay),
    Timed {
        display: BarDisplay,
        expires_at: std::time::Instant,
    },
}

struct TopBarState {
    normal: BarDisplay,
    unread: bool,
    sync_progress: Option<BarDisplay>,
    notice: Option<BarNotice>,
    last_applied: Option<BarDisplay>,
}

impl TopBarState {
    fn new(normal: BarDisplay, unread: bool) -> Self {
        Self {
            normal,
            unread,
            sync_progress: None,
            notice: None,
            last_applied: None,
        }
    }

    fn set_normal(&mut self, display: BarDisplay) {
        self.normal = display;
    }

    fn set_unread(&mut self, unread: bool) {
        self.unread = unread;
    }

    fn set_sync_progress(&mut self, progress: Option<BarDisplay>) {
        self.sync_progress = progress;
    }

    fn set_in_progress(&mut self, display: BarDisplay) {
        self.notice = Some(BarNotice::InProgress(display));
    }

    fn set_timed(&mut self, display: BarDisplay, now: std::time::Instant) {
        self.notice = Some(BarNotice::Timed {
            display,
            expires_at: now + BAR_NOTICE_DURATION,
        });
    }

    /// Expires any timed notice whose 5-second window has elapsed.
    /// Returns `true` when a notice just expired so the caller reads fresh health immediately.
    fn expire_if_due(&mut self, now: std::time::Instant) -> bool {
        let expired = matches!(
            self.notice,
            Some(BarNotice::Timed { expires_at, .. }) if now >= expires_at
        );
        if expired {
            self.notice = None;
        }
        expired
    }

    /// ONE single resolver for what the top bar displays at `now`.
    /// Priority:
    /// 1. Unreadable folder list (red) — never hidden by any action notice.
    /// 2. Live running sync / self-heal progress — never hidden by any action notice.
    /// 3. Active user action notice (in-progress or within its 5-second window).
    /// 4. Normal health status.
    fn resolve(&self, now: std::time::Instant) -> BarDisplay {
        if self.unread {
            return BarDisplay::new(BarTone::Red, config::unread_label());
        }
        if let Some(ref prog) = self.sync_progress {
            return prog.clone();
        }
        if let Some(ref notice) = self.notice {
            match notice {
                BarNotice::InProgress(d) => return d.clone(),
                BarNotice::Timed { display, expires_at } if now < *expires_at => {
                    return display.clone();
                }
                BarNotice::Timed { .. } => {}
            }
        }
        self.normal.clone()
    }
}

fn truncate_bar_name(name: &str, max_chars: usize) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return "Folder".to_string();
    }
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let prefix: String = trimmed.chars().take(keep).collect();
    format!("{}…", prefix.trim_end())
}

fn bar_backing_up(name: &str) -> BarDisplay {
    BarDisplay::new(
        BarTone::Amber,
        format!("Backing up {}...", truncate_bar_name(name, BAR_NAME_MAX_CHARS)),
    )
}

fn bar_backing_up_many(name: &str, index: usize, total: usize) -> BarDisplay {
    if total <= 1 {
        bar_backing_up(name)
    } else {
        BarDisplay::new(
            BarTone::Amber,
            format!(
                "Backing up {} ({} of {})...",
                truncate_bar_name(name, BAR_NAME_MAX_CHARS),
                index,
                total
            ),
        )
    }
}

fn bar_backup_result(name: &str, result: Result<&ops::SyncPairResult, &str>) -> BarDisplay {
    let short = truncate_bar_name(name, BAR_NAME_MAX_CHARS);
    match result {
        Ok(r) if r.outcome == "ok" && r.incomplete => BarDisplay::new(
            BarTone::Amber,
            format!("{} is backed up, but not completely", short),
        ),
        Ok(r) if r.outcome == "ok" => match r.files_backed_up {
            Some(1) => BarDisplay::new(
                BarTone::Green,
                format!("✔ {} is backed up (1 file)", short),
            ),
            Some(n) => BarDisplay::new(
                BarTone::Green,
                format!("✔ {} is backed up ({} files)", short, n),
            ),
            None => BarDisplay::new(
                BarTone::Green,
                format!("✔ {} is backed up", short),
            ),
        },
        _ => BarDisplay::new(BarTone::Red, format!("{} was not backed up", short)),
    }
}

fn bar_batch_backup_result(
    complete_ok: usize,
    incomplete_ok: usize,
    failed: usize,
) -> BarDisplay {
    let ok_total = complete_ok + incomplete_ok;
    let folder_word = |n: usize| if n == 1 { "folder" } else { "folders" };
    if failed > 0 && ok_total == 0 {
        let verb = if failed == 1 { "was" } else { "were" };
        BarDisplay::new(
            BarTone::Red,
            format!("{} {} {} not backed up", failed, folder_word(failed), verb),
        )
    } else if failed > 0 {
        let verb = if failed == 1 { "was" } else { "were" };
        BarDisplay::new(
            BarTone::Red,
            format!(
                "{} {} backed up, {} {} not backed up",
                ok_total,
                folder_word(ok_total),
                failed,
                verb
            ),
        )
    } else if incomplete_ok > 0 {
        BarDisplay::new(
            BarTone::Amber,
            format!(
                "{} {} backed up, {} not completely",
                ok_total,
                folder_word(ok_total),
                incomplete_ok
            ),
        )
    } else if complete_ok == 1 {
        BarDisplay::new(BarTone::Green, "✔ 1 folder is backed up")
    } else {
        BarDisplay::new(
            BarTone::Green,
            format!("✔ {} folders are backed up", complete_ok),
        )
    }
}

fn bar_auto_restore_toggled(name: &str, enabled: bool) -> BarDisplay {
    let short = truncate_bar_name(name, BAR_NAME_MAX_CHARS);
    let state = if enabled { "on" } else { "off" };
    BarDisplay::new(
        BarTone::Green,
        format!("✔ Auto-Restore is {} for {}", state, short),
    )
}

fn bar_stopped_protecting(name: &str) -> BarDisplay {
    let short = truncate_bar_name(name, BAR_NAME_MAX_CHARS);
    BarDisplay::new(
        BarTone::Green,
        format!("✔ {} is no longer protected", short),
    )
}

/// The ONLY place in the app that writes `health_text` and `health_color`.
fn apply_bar(
    app: &App,
    bar: &std::sync::Arc<std::sync::Mutex<TopBarState>>,
    now: std::time::Instant,
) {
    let Ok(mut b) = bar.lock() else { return };
    let next = b.resolve(now);
    if b.last_applied.as_ref() != Some(&next) {
        app.set_health_text(next.padded_text());
        app.set_health_color(next.tone.color());
        b.last_applied = Some(next);
    }
}

fn show_in_progress_bar_notice(
    app: &App,
    bar: &std::sync::Arc<std::sync::Mutex<TopBarState>>,
    display: BarDisplay,
) {
    let now = std::time::Instant::now();
    if let Ok(mut b) = bar.lock() {
        b.set_in_progress(display);
    }
    apply_bar(app, bar, now);
}

fn show_timed_bar_notice(
    app: &App,
    w: &slint::Weak<App>,
    bar: &std::sync::Arc<std::sync::Mutex<TopBarState>>,
    display: BarDisplay,
) {
    let now = std::time::Instant::now();
    let sync_active = synclog::read_status().map_or(false, |s| s.phase < 3);
    if let Ok(mut b) = bar.lock() {
        if !sync_active {
            b.set_sync_progress(None);
        }
        b.set_timed(display, now);
    }
    apply_bar(app, bar, now);
    spawn_health_refresh(w.clone(), bar.clone());
}

type HealthRefreshReq = (slint::Weak<App>, std::sync::Arc<std::sync::Mutex<TopBarState>>);

fn health_refresh_queue() -> &'static std::sync::Mutex<PendingRefreshQueue<HealthRefreshReq>> {
    static QUEUE: std::sync::OnceLock<std::sync::Mutex<PendingRefreshQueue<HealthRefreshReq>>> =
        std::sync::OnceLock::new();
    QUEUE.get_or_init(|| std::sync::Mutex::new(PendingRefreshQueue::new()))
}

/// Reads fresh health on a worker thread (coalesced so rapid clicks never pile up
/// `powershell.exe` calls) and updates the normal bar state through `apply_bar`.
fn spawn_health_refresh(
    w: slint::Weak<App>,
    bar: std::sync::Arc<std::sync::Mutex<TopBarState>>,
) {
    let first = {
        let Ok(mut q) = health_refresh_queue().lock() else {
            return;
        };
        q.request((w, bar))
    };
    let Some((mut cur_w, mut cur_bar)) = first else {
        return;
    };
    std::thread::spawn(move || loop {
        let h = health::get_health();
        let normal = BarDisplay::from_health(&h);
        let bar_ui = cur_bar.clone();
        let _ = cur_w.upgrade_in_event_loop(move |a| {
            let now = std::time::Instant::now();
            if let Ok(mut b) = bar_ui.lock() {
                b.set_normal(normal);
            }
            apply_bar(&a, &bar_ui, now);
        });
        match health_refresh_queue().lock() {
            Ok(mut q) => match q.take_next_or_finish() {
                Some((next_w, next_bar)) => {
                    cur_w = next_w;
                    cur_bar = next_bar;
                }
                None => break,
            },
            Err(_) => break,
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn make_sync_result(
        name: &str,
        outcome: &str,
        incomplete: bool,
        files_backed_up: Option<usize>,
    ) -> ops::SyncPairResult {
        ops::SyncPairResult {
            name: name.into(),
            path: format!("C:\\Data\\{}", name),
            outcome: outcome.into(),
            message: String::new(),
            incomplete,
            files_backed_up,
        }
    }

    #[test]
    fn test_pending_refresh_queue_never_drops_in_flight_request() {
        let mut q: PendingRefreshQueue<Vec<&str>> = PendingRefreshQueue::new();
        assert_eq!(q.request(vec!["a"]), Some(vec!["a"]));
        // Requests arriving while running are remembered, never dropped;
        // multiple overlapping requests coalesce to the newest list.
        assert_eq!(q.request(vec!["a", "b"]), None);
        assert_eq!(q.request(vec!["a", "b", "c"]), None);
        assert_eq!(q.take_next_or_finish(), Some(vec!["a", "b", "c"]));
        // Once the queued rerun finishes, the queue goes idle again.
        assert_eq!(q.take_next_or_finish(), None);
        assert_eq!(q.request(vec!["d"]), Some(vec!["d"]));
        assert_eq!(q.take_next_or_finish(), None);
    }

    #[test]
    fn test_bar_messages_cover_every_table_row() {
        // In progress (amber)
        assert_eq!(
            bar_backing_up("Saves"),
            BarDisplay::new(BarTone::Amber, "Backing up Saves...")
        );

        // Worked with many files / 1 file (green)
        let ok_many = make_sync_result("Saves", "ok", false, Some(195));
        assert_eq!(
            bar_backup_result("Saves", Ok(&ok_many)),
            BarDisplay::new(BarTone::Green, "✔ Saves is backed up (195 files)")
        );
        let ok_one = make_sync_result("Saves", "ok", false, Some(1));
        assert_eq!(
            bar_backup_result("Saves", Ok(&ok_one)),
            BarDisplay::new(BarTone::Green, "✔ Saves is backed up (1 file)")
        );

        // Nothing changed since last backup (green, no count)
        let unchanged = make_sync_result("Saves", "ok", false, None);
        assert_eq!(
            bar_backup_result("Saves", Ok(&unchanged)),
            BarDisplay::new(BarTone::Green, "✔ Saves is backed up")
        );

        // Backed up, but some files could not be read (amber, never green)
        let partial = make_sync_result("Saves", "ok", true, Some(10));
        assert_eq!(
            bar_backup_result("Saves", Ok(&partial)),
            BarDisplay::new(BarTone::Amber, "Saves is backed up, but not completely")
        );

        // Failed / skipped / error (red, never green)
        let failed = make_sync_result("Saves", "failed", false, None);
        assert_eq!(
            bar_backup_result("Saves", Ok(&failed)),
            BarDisplay::new(BarTone::Red, "Saves was not backed up")
        );
        let skipped = make_sync_result("Saves", "skipped", false, None);
        assert_eq!(
            bar_backup_result("Saves", Ok(&skipped)),
            BarDisplay::new(BarTone::Red, "Saves was not backed up")
        );
        assert_eq!(
            bar_backup_result("Saves", Err("disk full")),
            BarDisplay::new(BarTone::Red, "Saves was not backed up")
        );

        // Toggle Auto-Restore (green)
        assert_eq!(
            bar_auto_restore_toggled("Saves", true),
            BarDisplay::new(BarTone::Green, "✔ Auto-Restore is on for Saves")
        );
        assert_eq!(
            bar_auto_restore_toggled("Saves", false),
            BarDisplay::new(BarTone::Green, "✔ Auto-Restore is off for Saves")
        );

        // Stop Protecting (green)
        assert_eq!(
            bar_stopped_protecting("Saves"),
            BarDisplay::new(BarTone::Green, "✔ Saves is no longer protected")
        );

        // Find Game Saves batch results
        assert_eq!(
            bar_batch_backup_result(5, 0, 0),
            BarDisplay::new(BarTone::Green, "✔ 5 folders are backed up")
        );
        assert_eq!(
            bar_batch_backup_result(3, 1, 0),
            BarDisplay::new(BarTone::Amber, "4 folders backed up, 1 not completely")
        );
        assert_eq!(
            bar_batch_backup_result(3, 0, 2),
            BarDisplay::new(BarTone::Red, "3 folders backed up, 2 were not backed up")
        );
        assert_eq!(
            bar_batch_backup_result(0, 0, 2),
            BarDisplay::new(BarTone::Red, "2 folders were not backed up")
        );
    }

    #[test]
    fn test_bar_long_and_arabic_names_keep_trailing_words_visible() {
        let long_name = "A Very Long Folder Name That Would Otherwise Push The Suffix Off Screen";
        let ok = make_sync_result(long_name, "ok", false, Some(42));
        let msg = bar_backup_result(long_name, Ok(&ok));
        assert_eq!(msg.tone, BarTone::Green);
        assert!(msg.text.contains('…'), "long name should be truncated: {}", msg.text);
        assert!(
            msg.text.ends_with("is backed up (42 files)"),
            "words after name must stay visible: {}",
            msg.text
        );

        let partial = make_sync_result(long_name, "ok", true, Some(42));
        let pmsg = bar_backup_result(long_name, Ok(&partial));
        assert_eq!(pmsg.tone, BarTone::Amber);
        assert!(pmsg.text.ends_with("is backed up, but not completely"));

        // Short Arabic name kept intact
        let arabic = "حفظ الألعاب";
        let ar_ok = make_sync_result(arabic, "ok", false, Some(7));
        assert_eq!(
            bar_backup_result(arabic, Ok(&ar_ok)),
            BarDisplay::new(BarTone::Green, "✔ حفظ الألعاب is backed up (7 files)")
        );

        // Long Arabic name truncated cleanly on char boundary (no UTF-8 panic)
        let long_arabic = "مجلد حفظ الألعاب والملفات المهمة جداً جداً على جهاز الكمبيوتر";
        let ar_stop = bar_stopped_protecting(long_arabic);
        assert_eq!(ar_stop.tone, BarTone::Green);
        assert!(ar_stop.text.contains('…'));
        assert!(ar_stop.text.ends_with("is no longer protected"));
        assert!(truncate_bar_name(long_arabic, BAR_NAME_MAX_CHARS).chars().count() <= BAR_NAME_MAX_CHARS);
    }

    #[test]
    fn test_bar_five_second_expiry_new_action_and_priority_rules() {
        let t0 = Instant::now();
        let amber_normal = BarDisplay::new(BarTone::Amber, "⏳ Other: failed — will try again");
        let mut bar = TopBarState::new(amber_normal.clone(), false);

        // Starts on normal amber health
        assert_eq!(bar.resolve(t0), amber_normal);

        // Action starts -> amber in-progress notice
        bar.set_in_progress(bar_backing_up("Saves"));
        assert_eq!(
            bar.resolve(t0),
            BarDisplay::new(BarTone::Amber, "Backing up Saves...")
        );

        // Action succeeds -> green for 5 seconds
        let ok = make_sync_result("Saves", "ok", false, Some(12));
        let done_saves = bar_backup_result("Saves", Ok(&ok));
        bar.set_timed(done_saves.clone(), t0);
        assert_eq!(bar.resolve(t0 + Duration::from_secs(4)), done_saves);
        assert!(!bar.expire_if_due(t0 + Duration::from_secs(4)));

        // A new action during the 5 seconds replaces the old message and extends the 5s window
        let t_mid = t0 + Duration::from_secs(3);
        let toggled = bar_auto_restore_toggled("Saves", false);
        bar.set_timed(toggled.clone(), t_mid);
        assert_eq!(bar.resolve(t0 + Duration::from_secs(6)), toggled);
        assert!(!bar.expire_if_due(t0 + Duration::from_secs(6)));

        // Running daily backup is NEVER hidden by an active 5s notice
        let daily = BarDisplay::new(BarTone::Amber, "⠋ Syncing Game — 40%");
        bar.set_sync_progress(Some(daily.clone()));
        assert_eq!(bar.resolve(t0 + Duration::from_secs(6)), daily);
        bar.set_sync_progress(None);
        assert_eq!(bar.resolve(t0 + Duration::from_secs(6)), toggled);

        // Red unreadable folder list is NEVER hidden by an active 5s notice or sync progress
        bar.set_unread(true);
        let unread_disp = bar.resolve(t0 + Duration::from_secs(6));
        assert_eq!(unread_disp.tone, BarTone::Red);
        assert_eq!(unread_disp.text, config::unread_label());
        bar.set_unread(false);

        // After the 5 seconds end, notice expires and returns to normal amber status
        let t_after = t_mid + BAR_NOTICE_DURATION;
        assert!(bar.expire_if_due(t_after));
        assert_eq!(bar.resolve(t_after), amber_normal);

        // If normal health was refreshed to green (problem solved), expiry shows green immediately
        let green_normal = BarDisplay::new(BarTone::Green, "✔ 5 folders protected • 12:00 PM");
        bar.set_timed(done_saves.clone(), t_after);
        bar.set_normal(green_normal.clone());
        // Still shows the 5s notice before expiry (health timer does not clobber it)
        assert_eq!(bar.resolve(t_after + Duration::from_secs(2)), done_saves);
        // Once expired, immediately shows fresh green normal health
        assert!(bar.expire_if_due(t_after + BAR_NOTICE_DURATION));
        assert_eq!(bar.resolve(t_after + BAR_NOTICE_DURATION), green_normal);
    }
}
