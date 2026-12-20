use super::*;
use crate::config::RemoteHistoryEntry;
use crate::vfs::remote::Protocol;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn goto_dialog_collects_value_and_mode_by_keyboard() {
    let mut d = GotoDialog::new();
    for c in "0x1f".chars() {
        d.handle_key(key(KeyCode::Char(c)));
    }
    // Move the radio selection to "Hexadecimal offset" (mode 3).
    for _ in 0..3 {
        d.handle_key(key(KeyCode::Down));
    }
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::ViewerGoto(v, m)) => {
            assert_eq!(v, "0x1f");
            assert_eq!(m, crate::viewer::GotoMode::HexOffset);
        }
        _ => panic!("expected a ViewerGoto submit"),
    }
    // An empty value (or Esc) cancels rather than submitting.
    assert!(matches!(GotoDialog::new().handle_key(key(KeyCode::Enter)), DialogResult::Cancel));
    assert!(matches!(GotoDialog::new().handle_key(key(KeyCode::Esc)), DialogResult::Cancel));
}

#[test]
fn goto_dialog_mouse_selects_radio_and_buttons() {
    // 80x24 → the box is centered at {20,7,40,9}; inner {21,8,38,7}.
    let area = Rect::new(0, 0, 80, 24);
    let mut d = GotoDialog::new();
    for c in "12".chars() {
        d.handle_key(key(KeyCode::Char(c)));
    }
    // Radio rows are inner.y+1.. → row 11 is "Decimal offset" (index 2).
    assert!(matches!(d.handle_click(area, 25, 11), DialogResult::None));
    assert_eq!(d.mode, 2);
    // The button row is the last interior row (y=14); left half is OK.
    match d.handle_click(area, 25, 14) {
        DialogResult::Submit(Submit::ViewerGoto(v, m)) => {
            assert_eq!(v, "12");
            assert_eq!(m, crate::viewer::GotoMode::DecimalOffset);
        }
        _ => panic!("clicking OK submits"),
    }
    // The right half of the button row cancels.
    assert!(matches!(d.handle_click(area, 55, 14), DialogResult::Cancel));
}

#[test]
fn mount_path_and_password_inputs_submit() {
    // The mount-path input yields a Mount submit with the device + typed path.
    let mut d =
        InputDialog::new("Mount", "at:", "/mnt/x", InputPurpose::MountPath("/dev/sdb1".into()));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Mount { device, path }) => {
            assert_eq!(device, "/dev/sdb1");
            assert_eq!(path, "/mnt/x");
        }
        _ => panic!("expected Mount submit"),
    }
    // The password input is masked and submits the raw buffer (even empty).
    let mut d = InputDialog::password("Auth", "pw:", InputPurpose::SudoPassword);
    assert!(d.masked);
    d.handle_key(key(KeyCode::Char('s')));
    d.handle_key(key(KeyCode::Char('3')));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::SudoPassword(pw)) => assert_eq!(pw, "s3"),
        _ => panic!("expected SudoPassword submit"),
    }
}

#[test]
fn device_and_mount_action_menus() {
    let dev = |mp: Option<&str>| crate::mount::BlockDevice {
        name: "sdb1".into(),
        dev: "/dev/sdb1".into(),
        mountpoint: mp.map(str::to_string),
        ..Default::default()
    };
    // Unmounted device: the focused "Mount" button → MountDevice.
    let mut d = ConfirmDialog::device_menu(&dev(None));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::MountDevice(dev)) => assert_eq!(dev, "/dev/sdb1"),
        _ => panic!("expected MountDevice"),
    }
    // Mounted device: the only action is Unmount.
    let mut d = ConfirmDialog::device_menu(&dev(Some("/mnt/x")));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::AskUnmount(mp)) => assert_eq!(mp, "/mnt/x"),
        _ => panic!("expected AskUnmount"),
    }
    // Mount menu: second button is Sync.
    let mut d = ConfirmDialog::mount_menu("/mnt/x");
    d.handle_key(key(KeyCode::Right)); // focus "Sync"
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::SyncPath(mp)) => assert_eq!(mp, "/mnt/x"),
        _ => panic!("expected SyncPath"),
    }
}

fn bdev(name: &str, dev: &str, size: u64, removable: bool) -> crate::mount::BlockDevice {
    crate::mount::BlockDevice {
        name: name.into(),
        dev: dev.into(),
        size,
        removable,
        ..Default::default()
    }
}

#[test]
fn device_menu_offers_flash_and_create_image() {
    // Free device: [Mount, Format, Flash image, Create image, Cancel].
    let mut menu = ConfirmDialog::device_menu(&bdev("sdb", "/dev/sdb", 100, true));
    menu.handle_key(key(KeyCode::Right)); // Format
    menu.handle_key(key(KeyCode::Right)); // Flash image
    match menu.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::FlashBrowse(t)) => assert_eq!(t.dev, "/dev/sdb"),
        _ => panic!("expected FlashBrowse"),
    }
    let mut menu = ConfirmDialog::device_menu(&bdev("sdb", "/dev/sdb", 100, true));
    for _ in 0..3 {
        menu.handle_key(key(KeyCode::Right)); // → Create image
    }
    match menu.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::ImageBrowse(t)) => assert_eq!(t.dev, "/dev/sdb"),
        _ => panic!("expected ImageBrowse"),
    }
}

#[test]
fn image_save_dialog_builds_a_spec() {
    let src =
        crate::flash::FlashTarget { dev: "/dev/sdb".into(), size: 4096, ..Default::default() };
    // Start in an existing dir (the temp dir) and confirm with the default name.
    let mut d = ImageSaveDialog::new(src, std::env::temp_dir());
    d.focus = SaveFocus::Name; // jump to the name field
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::ImageSave(spec)) => {
            assert_eq!(spec.source.dev, "/dev/sdb");
            assert_eq!(spec.dest_name, "sdb.img", "default name from the device");
            assert_eq!(spec.dest_path, std::env::temp_dir().join("sdb.img"));
        }
        _ => panic!("expected ImageSave submit"),
    }
    // The overwrite confirm routes to DoImage.
    let spec = crate::flash::ImageSpec {
        source: crate::flash::FlashTarget {
            dev: "/dev/sdb".into(),
            size: 10,
            ..Default::default()
        },
        dest_path: "/tmp/x.img".into(),
        dest_name: "x.img".into(),
    };
    let mut ov = ConfirmDialog::image_overwrite(spec);
    assert!(matches!(ov.handle_key(key(KeyCode::Enter)), DialogResult::Submit(Submit::DoImage(_))));
}

#[test]
fn drive_dialog_anchors_over_its_panel() {
    // Alt-F1 → left panel (side 0), Alt-F2 → right panel (side 1); other dialogs
    // are not panel-anchored.
    assert_eq!(
        Dialog::Drive(DriveDialog::new(0, vec![], None, None, vec![], vec![], true)).anchor_panel(),
        Some(0)
    );
    assert_eq!(
        Dialog::Drive(DriveDialog::new(1, vec![], None, None, vec![], vec![], true)).anchor_panel(),
        Some(1)
    );
    assert_eq!(Dialog::Confirm(ConfirmDialog::quit()).anchor_panel(), None);
}

#[test]
fn drive_dialog_local_button_is_default() {
    // No drives, no sessions: the always-present Local button is the default.
    let mut d = DriveDialog::new(0, vec![], None, None, vec![], vec![], true);
    assert!(matches!(d.handle_key(key(KeyCode::Enter)), DialogResult::Submit(Submit::GoLocal(0))));
}

#[test]
fn drive_dialog_connection_buttons() {
    // No drives, no sessions: Local then SFTP/FTP/SCP. End lands on SCP.
    let mut d = DriveDialog::new(0, vec![], None, None, vec![], vec![], true);
    d.handle_key(key(KeyCode::End));
    assert!(matches!(
        d.handle_key(key(KeyCode::Enter)),
        DialogResult::Submit(Submit::OpenConnect(0, Protocol::Scp))
    ));
    // Right off Local → SFTP.
    let mut d = DriveDialog::new(1, vec![], None, None, vec![], vec![], true);
    d.handle_key(key(KeyCode::Right));
    assert!(matches!(
        d.handle_key(key(KeyCode::Enter)),
        DialogResult::Submit(Submit::OpenConnect(1, Protocol::Sftp))
    ));
}

#[test]
fn drive_dialog_volume_buttons_sit_beside_local() {
    // Every mounted volume gets a button, packed onto the Local row.
    let volumes = vec![
        crate::mount::Volume { name: "backup".into(), path: "/mnt/backup".into() },
        crate::mount::Volume { name: "USB-STICK".into(), path: "/run/media/bob/USB-STICK".into() },
    ];
    let mut d = DriveDialog::new(0, vec![], None, None, volumes, vec![], true);
    // Local stays the default; Right steps onto the first volume, Right again
    // onto the second.
    d.handle_key(key(KeyCode::Right));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::GoVolume(0, p)) => {
            assert_eq!(p, std::path::PathBuf::from("/mnt/backup"));
        }
        _ => panic!("expected GoVolume /mnt/backup"),
    }
    d.handle_key(key(KeyCode::Right));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::GoVolume(0, p)) => {
            assert_eq!(p, std::path::PathBuf::from("/run/media/bob/USB-STICK"));
        }
        _ => panic!("expected GoVolume /run/media/bob/USB-STICK"),
    }
}

#[test]
fn drive_dialog_sessions_switch_and_disconnect() {
    // One open session: a switch button + a ✕ disconnect button are present.
    let sessions = vec![(3usize, "sftp://u@host".to_string())];
    // current_session highlights the Session button, so Enter switches to it.
    let mut d = DriveDialog::new(0, vec![], None, Some(3), vec![], sessions.clone(), true);
    assert!(matches!(
        d.handle_key(key(KeyCode::Enter)),
        DialogResult::Submit(Submit::SwitchSession(0, 3))
    ));
    // Right of the highlighted session button → its ✕ (ask-disconnect).
    let mut d = DriveDialog::new(0, vec![], None, Some(3), vec![], sessions, true);
    d.handle_key(key(KeyCode::Right));
    assert!(matches!(
        d.handle_key(key(KeyCode::Enter)),
        DialogResult::Submit(Submit::AskDisconnectSession(3))
    ));
}

#[test]
fn drive_dialog_hides_remote_when_not_show_remote() {
    // Other panel is remote → show_remote=false: sessions and connect buttons are
    // gone; only Local (+ any drives) remains, so every position is Local.
    let sessions = vec![(1usize, "sftp://u@host".to_string())];
    let mut d = DriveDialog::new(0, vec![], None, None, vec![], sessions, false);
    // Home and End both land on Local (the sole item).
    d.handle_key(key(KeyCode::End));
    assert!(matches!(d.handle_key(key(KeyCode::Enter)), DialogResult::Submit(Submit::GoLocal(0))));
    d.handle_key(key(KeyCode::Home));
    assert!(matches!(d.handle_key(key(KeyCode::Enter)), DialogResult::Submit(Submit::GoLocal(0))));
}

#[test]
fn drive_dialog_letter_jumps_and_highlights_current() {
    // Windows-style: drive letters present, current drive highlighted.
    let mut d =
        DriveDialog::new(0, vec!['A', 'C', 'D', 'Z'], Some('C'), None, vec![], vec![], true);
    // A drive letter jumps straight to that drive.
    match d.handle_key(key(KeyCode::Char('z'))) {
        DialogResult::Submit(Submit::SetDrive(0, c)) => assert_eq!(c, 'Z'),
        _ => panic!("expected SetDrive Z"),
    }
    // Enter activates the highlighted (current) drive C.
    let mut d =
        DriveDialog::new(0, vec!['A', 'C', 'D', 'Z'], Some('C'), None, vec![], vec![], true);
    assert!(matches!(
        d.handle_key(key(KeyCode::Enter)),
        DialogResult::Submit(Submit::SetDrive(0, 'C'))
    ));
}

#[test]
fn flash_target_picker_enforces_size() {
    let devs = vec![
        bdev("sda", "/dev/sda", 1_000, false), // too small
        bdev("sdb", "/dev/sdb", 10_000, true), // fits
    ];
    let img = std::path::PathBuf::from("/img/x.iso");
    // Preselect the big device → Enter flashes it.
    let mut d =
        FlashTargetDialog::new(img.clone(), "x.iso".into(), 5_000, devs.clone(), Some("/dev/sdb"));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::FlashSelected(spec)) => {
            assert_eq!(spec.target.dev, "/dev/sdb");
            assert_eq!(spec.image_size, 5_000);
        }
        _ => panic!("expected FlashSelected"),
    }
    // The default (first) device is too small → Enter is refused.
    let mut d = FlashTargetDialog::new(img, "x.iso".into(), 5_000, devs, None);
    assert!(matches!(d.handle_key(key(KeyCode::Enter)), DialogResult::None));
}

#[test]
fn flash_confirmations_emit_expected_submits() {
    let spec = |removable: bool| crate::flash::FlashSpec {
        image_path: "/x.iso".into(),
        image_name: "x.iso".into(),
        image_size: 10,
        target: crate::flash::FlashTarget {
            dev: "/dev/sdb".into(),
            size: 100,
            removable,
            ..Default::default()
        },
    };
    // Removable → straight to the destructive confirm, which starts on Cancel;
    // "Flash" → DoFlash.
    let mut d = ConfirmDialog::flash_confirm(spec(true));
    assert!(matches!(d.handle_key(key(KeyCode::Enter)), DialogResult::Cancel));
    let mut d = ConfirmDialog::flash_confirm(spec(true));
    // A letter only moves to the button on a destructive question.
    assert!(matches!(d.handle_key(key(KeyCode::Char('y'))), DialogResult::None));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::DoFlash(s)) => assert_eq!(s.target.dev, "/dev/sdb"),
        _ => panic!("expected DoFlash"),
    }
    // The format confirm likewise starts on Cancel.
    let fmt = crate::mount::FormatSpec {
        dev: "/dev/sdb1".into(),
        fs: crate::mount::FsType::Vfat,
        label: String::new(),
        quick: false,
        inode_bytes: String::new(),
    };
    let mut d = ConfirmDialog::format(fmt, "/dev/sdb1 (Stick, 8 GB, vfat)");
    assert!(d.message.contains("Stick, 8 GB"), "{}", d.message);
    assert!(matches!(d.handle_key(key(KeyCode::Enter)), DialogResult::Cancel));
    // Non-removable danger defaults to Cancel; "Continue" → FlashConfirm.
    let mut d = ConfirmDialog::flash_danger(spec(false));
    assert!(matches!(d.handle_key(key(KeyCode::Enter)), DialogResult::Cancel));
    let mut d = ConfirmDialog::flash_danger(spec(false));
    d.handle_key(key(KeyCode::Left)); // focus "Continue"
    assert!(matches!(
        d.handle_key(key(KeyCode::Enter)),
        DialogResult::Submit(Submit::FlashConfirm(_))
    ));
    // Abort prompt: Resume (default) vs really-abort.
    let mut d = ConfirmDialog::abort_flash(7);
    assert!(matches!(d.handle_key(key(KeyCode::Enter)), DialogResult::Submit(Submit::FlashResume)));
    let mut d = ConfirmDialog::abort_flash(7);
    d.handle_key(key(KeyCode::Right));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::FlashAbort(id)) => assert_eq!(id, 7),
        _ => panic!("expected FlashAbort"),
    }
}

#[test]
fn file_browser_filters_and_picks() {
    let nanos =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("rc_fb_{}_{nanos}", std::process::id()));
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("disk.img"), b"x").unwrap();
    std::fs::write(dir.join("notes.txt"), b"x").unwrap();
    let target = crate::flash::FlashTarget {
        dev: "/dev/sdb".into(),
        size: 100,
        removable: true,
        ..Default::default()
    };
    let mut d = FileBrowserDialog::new(target, dir.clone());
    // The default *.img/*.iso/... filter shows the image + dirs, not the .txt.
    assert!(d.entries.iter().any(|e| e.name == "disk.img" && !e.is_dir));
    assert!(d.entries.iter().any(|e| e.name == "sub" && e.is_dir));
    assert!(!d.entries.iter().any(|e| e.name == "notes.txt"));
    // Picking the image emits its path + the target device.
    d.cursor = d.entries.iter().position(|e| e.name == "disk.img").unwrap();
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::FlashBrowsePicked(p, t)) => {
            assert_eq!(p, dir.join("disk.img"));
            assert_eq!(t.dev, "/dev/sdb");
        }
        _ => panic!("expected FlashBrowsePicked"),
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn progress_dialog_estimates_time() {
    let mut p = ProgressDialog::new(1, "Flashing");
    p.total_total = 1000;
    p.total_done = 500;
    assert_eq!(p.eta_text(), "--:--", "no speed sample yet");
    p.chart.samples.push((500.0, 100.0)); // 100 B/s, 500 left → 5 s
    assert_eq!(p.eta_text(), "00:05");
}

#[test]
fn indeterminate_progress_abort_is_clickable_but_determinate_is_not() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let theme = crate::ui::theme::Theme::mc();
    let area = Rect::new(0, 0, 80, 24);

    // Indeterminate scan dialog: the Abort button (centered on the last interior
    // row of the 64x8 centered box) is hit-testable.
    let mut d = Dialog::Progress(ProgressDialog::scan(7, "Find duplicates", "duplicates"));
    let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
    t.draw(|f| d.render(f, area, &theme, None)).unwrap();
    // Box centered(80x24, 64, 8): origin (8,8); inner (9,9,62,6); button row 14.
    assert!(
        matches!(d.handle_click(area, 40, 14), DialogResult::Abort(7)),
        "clicking the scan dialog's Abort button cancels it"
    );
    assert!(
        matches!(d.handle_click(area, 40, 10), DialogResult::None),
        "a click elsewhere does nothing"
    );

    // A determinate (copy) progress dialog ignores clicks entirely.
    let mut c = Dialog::Progress(ProgressDialog::new(8, "Copying"));
    t.draw(|f| c.render(f, area, &theme, None)).unwrap();
    for row in 0..24 {
        assert!(matches!(c.handle_click(area, 40, row), DialogResult::None));
    }
}

#[test]
fn unmount_danger_defaults_to_cancel_and_confirms_explicitly() {
    // The red essential-mount warning defaults focus to Cancel, so a stray
    // Enter is harmless.
    let mut d = ConfirmDialog::unmount_danger("/");
    assert!(d.danger, "dialog flagged dangerous");
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Cancel => {}
        _ => panic!("default focus must be Cancel"),
    }
    // Choosing "Unmount anyway" still goes through to DoUnmount.
    let mut d = ConfirmDialog::unmount_danger("/boot");
    d.handle_key(key(KeyCode::Left)); // move focus to "Unmount anyway"
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::DoUnmount(mp)) => assert_eq!(mp, "/boot"),
        _ => panic!("expected DoUnmount"),
    }
}

#[test]
fn formatter_collects_a_format_spec() {
    let mut d = FormDialog::format("/dev/sdb1".into());
    // The Filesystem field is now an Enter-opened dropdown; Tab past it so Enter
    // submits with the default (FAT32) rather than opening the list.
    d.handle_key(key(KeyCode::Tab));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Format(spec)) => {
            assert_eq!(spec.dev, "/dev/sdb1");
            assert_eq!(spec.fs, crate::mount::FsType::Fat32); // default choice
        }
        _ => panic!("expected Format submit"),
    }
}

#[test]
fn choice_dropdown_cursor_moves_freely() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let theme = crate::ui::theme::Theme::mc();
    let mut d = FormDialog::format("/dev/sdb1".into()); // 8 filesystem options
    // A short screen, so the 8 options cannot all fit and the window must scroll.
    // (On a tall screen the dropdown simply overflows the dialog and shows them
    // all — see `choice_dropdown_overflows_the_dialog_on_a_tall_screen`.)
    let mut t = Terminal::new(TestBackend::new(60, 9)).unwrap();
    macro_rules! render {
        () => {
            t.draw(|f| d.render(f, f.area(), &theme, None)).unwrap();
        };
    }
    d.handle_key(key(KeyCode::Enter)); // open the dropdown (sel = 0)
    render!();
    assert_eq!(d.open_choice_state(), Some((0, 0)));
    // Scroll to the last option so the window has scrolled (top > 0).
    for _ in 0..7 {
        d.handle_key(key(KeyCode::Down));
        render!();
    }
    let (sel_hi, top_hi) = d.open_choice_state().unwrap();
    assert_eq!(sel_hi, 7);
    assert!(top_hi > 0, "the window scrolled to keep the highlight visible");
    // Moving up moves the highlight but does NOT scroll the window (free cursor,
    // not pinned to the bottom edge) until it reaches the top of the window.
    d.handle_key(key(KeyCode::Up));
    render!();
    let (sel_up, top_up) = d.open_choice_state().unwrap();
    assert_eq!(sel_up, 6, "the highlight moved up one");
    assert_eq!(top_up, top_hi, "the window did not scroll — the cursor moved freely");
}

#[test]
fn choice_dropdown_overflows_the_dialog_on_a_tall_screen() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let theme = crate::ui::theme::Theme::mc();
    // The Format dialog is only a handful of rows tall, but its 8-option list is
    // sized against the screen, so nothing is clipped to the dialog's border and
    // no scrolling is needed.
    let mut d = FormDialog::format("/dev/sdb1".into());
    let mut t = Terminal::new(TestBackend::new(60, 30)).unwrap();
    d.handle_key(key(KeyCode::Enter)); // open the dropdown
    t.draw(|f| d.render(f, f.area(), &theme, None)).unwrap();
    // Walking to the last option never scrolls the window: every option is shown.
    for _ in 0..7 {
        d.handle_key(key(KeyCode::Down));
        t.draw(|f| d.render(f, f.area(), &theme, None)).unwrap();
    }
    assert_eq!(
        d.open_choice_state(),
        Some((7, 0)),
        "all options fit on a tall screen, so the list never scrolls"
    );
    // The last option is really on screen, below where the small dialog ends.
    let buf = t.backend().buffer();
    let mut s = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            s.push_str(buf[(x, y)].symbol());
        }
        s.push('\n');
    }
    let last = crate::mount::FsType::ALL.last().unwrap().label();
    assert!(s.contains(last), "the whole option list is drawn (looking for {last}): {s}");
}

#[test]
fn text_buttons_sit_at_both_edges_of_the_button_row() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let theme = crate::ui::theme::Theme::mc();
    // Without graphics the buttons are drawn as text; they must still be pinned
    // to the left and right edges (like the graphical ones) rather than packed
    // to the left with all the slack trailing off the right.
    let cfg = crate::config::Config::default();
    let mut d = FormDialog::settings(&cfg, true);
    let area = Rect::new(0, 0, 80, 24);
    let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
    t.draw(|f| d.render(f, area, &theme, None)).unwrap();
    let buf = t.backend().buffer();
    let row_text = |y: u16| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>();

    let y = (0..buf.area.height).find(|&y| row_text(y).contains("OK")).expect("a button row");
    // Scan by cell, not by byte: the box-drawing border is multi-byte, so
    // `str::find` would report a byte offset rather than a column.
    let at = |x: u16| buf[(x, y)].symbol().to_string();
    let ok_at = (0..buf.area.width).find(|&x| at(x) == "[").expect("the OK button is bracketed");
    let cancel_at = (0..buf.area.width).rfind(|&x| at(x) == "]").expect("Cancel is bracketed");

    // The dialog's own interior bounds on this row (inside its border).
    let rect = d.outer_rect(area);
    let (left, right) = (rect.x + 1, rect.x + rect.width - 2);
    assert_eq!(ok_at, left, "OK starts at the interior's left edge");
    assert_eq!(cancel_at, right, "Cancel ends at the interior's right edge");
    // The row is balanced: the gaps at either end match within a cell.
    let (lead, trail) = (ok_at - left, right - cancel_at);
    assert!(
        lead.abs_diff(trail) <= 1,
        "button row is lopsided: {lead} vs {trail} — {}",
        row_text(y)
    );
}

#[test]
fn open_choice_dropdown_is_drawn_over_the_button_row() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let theme = crate::ui::theme::Theme::mc();
    // The dropdown spills past the dialog interior, so it crosses the OK/Cancel
    // row. As a popup it must win: the buttons are drawn first, the list last.
    let mut d = FormDialog::format("/dev/sdb1".into());
    let mut t = Terminal::new(TestBackend::new(60, 30)).unwrap();
    d.handle_key(key(KeyCode::Enter)); // open the dropdown
    t.draw(|f| d.render(f, f.area(), &theme, None)).unwrap();
    let buf = t.backend().buffer();
    let row_text = |y: u16| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>();
    // Find the row holding an option that sits below the dialog's own button row.
    let opt = crate::mount::FsType::ALL.last().unwrap().label();
    let opt_row = (0..buf.area.height)
        .find(|&y| row_text(y).contains(opt))
        .expect("the last option is drawn somewhere");
    // No button text may share a row with the list — that would mean it painted
    // through the dropdown (the bug this guards).
    for y in 0..buf.area.height {
        let line = row_text(y);
        let has_option = crate::mount::FsType::ALL.iter().any(|f| line.contains(f.label()));
        if has_option {
            assert!(
                !line.contains("Tab/") && !line.contains("Cancel"),
                "the button/hint row bled through the dropdown on row {y}: {line}"
            );
        }
    }
    let _ = opt_row;
}

#[test]
fn choice_dropdown_opens_navigates_and_selects() {
    let mut d = FormDialog::format("/dev/sdb1".into());
    // Enter on the focused Filesystem Choice opens its dropdown (does not submit).
    assert!(matches!(d.handle_key(key(KeyCode::Enter)), DialogResult::None));
    // Down highlights the next option, Enter confirms it (FsType::ALL = FAT32,
    // NTFS, …, so index 1 is NTFS).
    d.handle_key(key(KeyCode::Down));
    assert!(matches!(d.handle_key(key(KeyCode::Enter)), DialogResult::None));
    // Tab off the (now closed) Choice, then Enter submits with the chosen NTFS.
    d.handle_key(key(KeyCode::Tab));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Format(spec)) => {
            assert_eq!(spec.fs, crate::mount::FsType::Ntfs);
        }
        _ => panic!("expected Format submit with the chosen filesystem"),
    }
}

#[test]
fn create_mountpoint_confirm_yields_mount_create() {
    let mut d = ConfirmDialog::create_mountpoint("/dev/sdb1", "/mnt/new");
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::MountCreate { device, path }) => {
            assert_eq!(device, "/dev/sdb1");
            assert_eq!(path, "/mnt/new");
        }
        _ => panic!("expected MountCreate submit"),
    }
}

#[test]
fn the_confirmations_tab_collects_toggles() {
    let cfg = crate::config::Config::default(); // delete=T, overwrite=T, execute=F, exit=T
    let confirmations = || FormDialog::settings(&cfg, true).on_tab(SettingsTab::Confirmations);
    // Submitting the defaults reflects the config.
    let mut d = confirmations();
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Settings(v)) => {
            assert!(v.confirm_delete && v.confirm_overwrite && !v.confirm_execute);
            assert!(v.confirm_unmount && v.confirm_exit && v.use_trash);
        }
        _ => panic!("expected a Settings submit"),
    }
    // The tab opens on its first field, Confirm delete: Space toggles it and
    // Enter then submits.
    let mut d = confirmations();
    d.handle_key(key(KeyCode::Char(' ')));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Settings(v)) => assert!(!v.confirm_delete),
        _ => panic!("expected a Settings submit"),
    }
}

#[test]
fn mix_rgb_blends_endpoints() {
    use ratatui::style::Color;
    let a = Color::Rgb(0, 0, 0);
    let b = Color::Rgb(100, 200, 50);
    assert_eq!(mix_rgb(a, b, 0.0), a);
    assert_eq!(mix_rgb(a, b, 1.0), b);
    assert_eq!(mix_rgb(a, b, 0.5), Color::Rgb(50, 100, 25));
}

#[test]
fn save_discard_cancel_has_three_buttons() {
    // Save.
    let mut d = ConfirmDialog::editor_quit("notes.txt");
    assert_eq!(d.buttons.len(), 3);
    assert!(matches!(
        d.handle_key(key(KeyCode::Enter)),
        DialogResult::Submit(Submit::EditorSaveQuit)
    ));

    // Discard via its hotkey.
    let mut d = ConfirmDialog::editor_quit("notes.txt");
    assert!(matches!(
        d.handle_key(key(KeyCode::Char('d'))),
        DialogResult::Submit(Submit::EditorDiscardQuit)
    ));

    // Cancel via its hotkey resumes editing (no submit).
    let mut d = ConfirmDialog::editor_quit("notes.txt");
    assert!(matches!(d.handle_key(key(KeyCode::Char('c'))), DialogResult::Cancel));

    // Esc still cancels.
    let mut d = ConfirmDialog::diff_quit();
    assert!(matches!(d.handle_key(key(KeyCode::Esc)), DialogResult::Cancel));

    // Focus the third button with Tab×2, then Enter cancels.
    let mut d = ConfirmDialog::diff_quit();
    d.handle_key(key(KeyCode::Tab));
    d.handle_key(key(KeyCode::Tab));
    assert_eq!(d.focus, 2);
    assert!(matches!(d.handle_key(key(KeyCode::Enter)), DialogResult::Cancel));
}

#[test]
fn two_button_confirm_still_works() {
    let mut d = ConfirmDialog::quit();
    assert_eq!(d.buttons.len(), 2);
    assert!(matches!(d.handle_key(key(KeyCode::Char('n'))), DialogResult::Cancel));
    let mut d = ConfirmDialog::quit();
    assert!(matches!(d.handle_key(key(KeyCode::Char('y'))), DialogResult::Submit(Submit::Quit)));
}

#[test]
fn ssh_config_hosts_follow_the_recent_ones_in_the_host_dropdown() {
    use crate::vfs::remote::sshconfig::SshConfig;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let cfg = SshConfig::parse(
        "Host db\n  HostName db.internal\n  User dba\n  Port 2222\n  ProxyJump bastion\nHost old *.wild\n",
        std::path::Path::new("/nowhere"),
    );
    let recent = vec![RemoteHistoryEntry {
        protocol: "sftp".into(),
        host: "old".into(),
        port: 22,
        user: "me".into(),
        path: String::new(),
        passive: true,
        key_file: String::new(),
    }];
    let mut d = FormDialog::connect_with_config(Protocol::Sftp, 0, recent, &cfg);
    d.handle_key(key(KeyCode::Down)); // open the dropdown
    let theme = crate::ui::theme::Theme::mc();
    let mut t = Terminal::new(TestBackend::new(100, 20)).unwrap();
    t.draw(|f| d.render(f, f.area(), &theme, None)).unwrap();
    let b = t.backend().buffer();
    let screen: String = (0..b.area.height)
        .flat_map(|y| (0..b.area.width).map(move |x| (x, y)))
        .map(|p| b[p].symbol().to_string())
        .collect();
    assert!(screen.contains("db   dba@db.internal:2222 via bastion   (ssh config)"), "{screen}");
    assert!(!screen.contains("wild"), "a wildcard isn't a host");
    // The second entry (old is already a recent one): the alias goes in as the
    // host, so the connection follows the config.
    d.handle_key(key(KeyCode::Down));
    d.handle_key(key(KeyCode::Enter));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Connect(_, creds)) => {
            assert_eq!((creds.host.as_str(), creds.port, creds.user.as_str()), ("db", 2222, "dba"));
            assert_eq!(creds.key_file, "", "keys come from the config");
        }
        _ => panic!("expected a Connect submit"),
    }
}

#[test]
fn connect_history_dropdown_fills_fields() {
    let history = vec![
        RemoteHistoryEntry {
            protocol: "sftp".into(),
            host: "a.example".into(),
            port: 2222,
            user: "alice".into(),
            path: "/srv".into(),
            passive: true,
            key_file: String::new(),
        },
        // A different protocol must be filtered out of the dropdown.
        RemoteHistoryEntry {
            protocol: "ftp".into(),
            host: "nope".into(),
            port: 21,
            user: String::new(),
            path: String::new(),
            passive: false,
            key_file: String::new(),
        },
    ];
    let mut d = FormDialog::connect(Protocol::Sftp, 1, history);

    // ↓ on the Host field opens the dropdown; Enter selects the only entry.
    assert!(matches!(d.handle_key(key(KeyCode::Down)), DialogResult::None));
    assert!(matches!(d.handle_key(key(KeyCode::Enter)), DialogResult::None));

    // Submitting now yields the filled-in connection.
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Connect(side, creds)) => {
            assert_eq!(side, 1);
            assert_eq!(creds.host, "a.example");
            assert_eq!(creds.port, 2222);
            assert_eq!(creds.user, "alice");
            assert_eq!(creds.path, "/srv");
        }
        _ => panic!("expected a Connect submit"),
    }
}

#[test]
fn down_does_not_open_dropdown_without_history() {
    let mut d = FormDialog::connect(Protocol::Scp, 0, vec![]);
    // With no history, ↓ just moves focus to the next field (no dropdown).
    d.handle_key(key(KeyCode::Down));
    assert!(d.connect.as_ref().is_some_and(|c| !c.open));
    assert_eq!(d.form.focus, 1);
}

#[test]
fn connect_form_field_six_is_pasv_for_ftp_and_a_key_file_for_ssh() {
    // Field 5 is protocol-specific but always present, so every other field
    // keeps its index: PASV (a checkbox) on FTP, key file (text) on SFTP/SCP.
    for proto in [Protocol::Ftp, Protocol::Sftp, Protocol::Scp] {
        assert_eq!(FormDialog::connect(proto, 0, vec![]).form.field_count(), 6);
    }

    // A fresh SSH form yields no key file (meaning "agent / default keys") and,
    // importantly, does not read the text field as a ticked PASV checkbox.
    let mut d = FormDialog::connect(Protocol::Sftp, 0, vec![]);
    for c in "h.example".chars() {
        d.handle_key(key(KeyCode::Char(c)));
    }
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Connect(_, creds)) => {
            assert!(creds.key_file.is_empty(), "no key file by default");
            assert!(!creds.passive, "a text field must not read as ticked PASV");
        }
        _ => panic!("expected a Connect submit"),
    }

    // Typing a key file on an SSH form carries it through to the credentials,
    // and leaves `passive` alone.
    let mut d = FormDialog::connect(Protocol::Sftp, 0, vec![]);
    for c in "h.example".chars() {
        d.handle_key(key(KeyCode::Char(c)));
    }
    for _ in 0..5 {
        d.handle_key(key(KeyCode::Tab));
    }
    for c in "~/.ssh/id_work".chars() {
        d.handle_key(key(KeyCode::Char(c)));
    }
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Connect(_, creds)) => {
            assert_eq!(creds.key_file, "~/.ssh/id_work");
            assert!(creds.key_passphrase.is_empty(), "no passphrase collected yet");
        }
        _ => panic!("expected a Connect submit"),
    }

    // An FTP form still reads its checkbox, and reports no key file.
    let mut d = FormDialog::connect(Protocol::Ftp, 0, vec![]);
    for c in "h.example".chars() {
        d.handle_key(key(KeyCode::Char(c)));
    }
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Connect(_, creds)) => {
            assert!(creds.passive, "PASV still defaults on for FTP");
            assert!(creds.key_file.is_empty(), "a checkbox must not read as a key file");
        }
        _ => panic!("expected a Connect submit"),
    }
}

#[test]
fn ftps_connects_like_ftp_with_its_own_history() {
    let entry = |protocol: &str, host: &str| RemoteHistoryEntry {
        protocol: protocol.into(),
        host: host.into(),
        port: 21,
        user: "u".into(),
        path: String::new(),
        passive: true,
        key_file: String::new(),
    };
    let mut d = FormDialog::connect(
        Protocol::Ftps,
        0,
        vec![entry("ftp", "plain"), entry("ftps", "secure")],
    );
    assert!(d.title.starts_with("FTPS"), "{}", d.title);
    // ↓ opens this protocol's history only: the FTPS server.
    d.handle_key(key(KeyCode::Down));
    d.handle_key(key(KeyCode::Enter));
    // From the password field (where picking an entry leaves the focus), Tab
    // on to the PASV checkbox, as on an FTP form, and untick it.
    for _ in 0..2 {
        d.handle_key(key(KeyCode::Tab));
    }
    d.handle_key(key(KeyCode::Char(' ')));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Connect(_, creds)) => {
            assert_eq!(
                (creds.protocol, creds.host.as_str(), creds.port),
                (Protocol::Ftps, "secure", 21)
            );
            assert!(!creds.passive, "the PASV box is there");
        }
        _ => panic!("expected a Connect submit"),
    }
    assert_eq!(
        FormDialog::connect_from(&entry("ftps", "x"), 0).map(|d| d.title.starts_with("FTPS")),
        Some(true)
    );
}

#[test]
fn a_changed_certificate_is_a_warning_with_cancel_first() {
    let failure = crate::vfs::remote::tls::CertFailure {
        host_port: "files.example:21".into(),
        sha256: "AB".repeat(32),
        subject: "CN=files.example".into(),
        issuer: "CN=files.example".into(),
        not_after: "2030-01-01 00:00:00 UTC".into(),
        reason: "it is self-signed".into(),
        pinned_other: false,
    };
    let d = ConfirmDialog::untrusted_certificate(&failure);
    assert!(!d.danger && d.focus == 0);
    assert!(d.message.contains("files.example:21") && d.message.contains(&"AB".repeat(16)));
    let mut d = ConfirmDialog::untrusted_certificate(&crate::vfs::remote::tls::CertFailure {
        pinned_other: true,
        ..failure
    });
    assert!(d.danger);
    assert_eq!(d.title, "Certificate changed");
    // Enter on the focused Cancel doesn't trust it.
    assert!(matches!(d.handle_key(key(KeyCode::Enter)), DialogResult::Cancel));
}

#[test]
fn ftp_connect_passive_defaults_on_and_can_be_unticked() {
    // Fresh FTP form: PASV is on by default.
    let mut d = FormDialog::connect(Protocol::Ftp, 0, vec![]);
    for c in "h.example".chars() {
        d.handle_key(key(KeyCode::Char(c)));
    }
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Connect(_, creds)) => {
            assert!(matches!(creds.protocol, Protocol::Ftp));
            assert!(creds.passive, "passive on by default");
        }
        _ => panic!("expected a Connect submit"),
    }

    // Tab to the PASV checkbox (field 5) and Space to untick it.
    let mut d = FormDialog::connect(Protocol::Ftp, 0, vec![]);
    for c in "h.example".chars() {
        d.handle_key(key(KeyCode::Char(c)));
    }
    for _ in 0..5 {
        d.handle_key(key(KeyCode::Tab));
    }
    d.handle_key(key(KeyCode::Char(' ')));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Connect(_, creds)) => {
            assert!(!creds.passive, "PASV unticked → active mode");
        }
        _ => panic!("expected a Connect submit"),
    }
}

#[test]
fn connect_history_restores_the_passive_choice() {
    // A remembered FTP server with PASV off reconnects in active mode.
    let history = vec![RemoteHistoryEntry {
        protocol: "ftp".into(),
        host: "ftp.example".into(),
        port: 21,
        user: "u".into(),
        path: "/pub".into(),
        passive: false,
        key_file: String::new(),
    }];
    let mut d = FormDialog::connect(Protocol::Ftp, 0, history);
    d.handle_key(key(KeyCode::Down)); // open the recent-servers dropdown
    d.handle_key(key(KeyCode::Enter)); // pick the only entry (fills fields + PASV)
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Connect(_, creds)) => {
            assert_eq!(creds.host, "ftp.example");
            assert!(!creds.passive, "the remembered active-mode choice is restored");
        }
        _ => panic!("expected a Connect submit"),
    }
}

#[test]
fn connect_history_restores_the_key_file() {
    // A remembered SSH server reconnects with the same key, without retyping it.
    let history = vec![RemoteHistoryEntry {
        protocol: "sftp".into(),
        host: "ssh.example".into(),
        port: 22,
        user: "u".into(),
        path: "/srv".into(),
        passive: true,
        key_file: "~/.ssh/id_work".into(),
    }];
    let mut d = FormDialog::connect(Protocol::Sftp, 0, history);
    d.handle_key(key(KeyCode::Down)); // open the recent-servers dropdown
    d.handle_key(key(KeyCode::Enter)); // pick the only entry
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Connect(_, creds)) => {
            assert_eq!(creds.host, "ssh.example");
            assert_eq!(creds.key_file, "~/.ssh/id_work", "the key file came back");
            // `passive` is meaningless for SSH and must not be picked up from
            // the text field sharing index 5.
            assert!(!creds.passive);
        }
        _ => panic!("expected a Connect submit"),
    }
}

#[test]
fn connect_dialog_renders_chevron_and_dropdown() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let history = vec![RemoteHistoryEntry {
        protocol: "sftp".into(),
        host: "host.example".into(),
        port: 22,
        user: "bob".into(),
        path: "/home".into(),
        passive: true,
        key_file: String::new(),
    }];
    let mut d = FormDialog::connect(Protocol::Sftp, 0, history);
    let theme = crate::ui::theme::Theme::mc();
    let mut t = Terminal::new(TestBackend::new(80, 20)).unwrap();

    let dump = |t: &Terminal<TestBackend>| {
        let b = t.backend().buffer();
        let mut s = String::new();
        for y in 0..b.area.height {
            for x in 0..b.area.width {
                s.push_str(b[(x, y)].symbol());
            }
        }
        s
    };

    t.draw(|f| d.render(f, f.area(), &theme, None)).unwrap();
    assert!(dump(&t).contains('▼'), "chevron shown on the host field");

    d.handle_key(key(KeyCode::Down)); // open the dropdown
    t.draw(|f| d.render(f, f.area(), &theme, None)).unwrap();
    let s = dump(&t);
    assert!(s.contains("Recent"), "dropdown box title");
    assert!(s.contains("bob@host.example:22"), "history entry label");
}

#[test]
fn multi_rename_mouse_focuses_and_toggles_fields() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let sources = vec![VfsPath::local("/tmp/one.txt"), VfsPath::local("/tmp/two.txt")];
    let mut d = MultiRenameDialog::new(sources, "20260101".into(), "120000".into(), 1);
    let theme = crate::ui::theme::Theme::mc();
    let mut t = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let area = ratatui::layout::Rect::new(0, 0, 100, 30);

    // Cell-accurate substring search: returns the (column, row) where `needle`
    // starts (byte offsets would be wrong on rows with multibyte box-drawing).
    let find = |t: &Terminal<TestBackend>, needle: &str| -> Option<(u16, u16)> {
        let b = t.backend().buffer();
        let nlen = needle.chars().count() as u16;
        for y in 0..b.area.height {
            for x in 0..=b.area.width.saturating_sub(nlen) {
                let mut s = String::new();
                for k in 0..nlen {
                    s.push_str(b[(x + k, y)].symbol());
                }
                if s == needle {
                    return Some((x, y));
                }
            }
        }
        None
    };

    // Render once so the dialog records its clickable field geometry.
    t.draw(|f| d.render(f, f.area(), &theme, None)).unwrap();
    assert!(find(&t, "[ ] Case sensitive").is_some(), "checkbox starts unchecked");
    assert!(find(&t, "unchanged").is_some(), "case starts unchanged");

    // Clicking the checkbox toggles it on.
    let (cx, cy) = find(&t, "Case sensitive").unwrap();
    d.handle_click(area, cx, cy);
    t.draw(|f| d.render(f, f.area(), &theme, None)).unwrap();
    assert!(find(&t, "[x] Case sensitive").is_some(), "click toggled the checkbox on");

    // Clicking the case chooser cycles unchanged → lowercase.
    let (kx, ky) = find(&t, "Case:").unwrap();
    d.handle_click(area, kx, ky);
    t.draw(|f| d.render(f, f.area(), &theme, None)).unwrap();
    assert!(find(&t, "lowercase").is_some(), "click cycled the case mode");
}

#[test]
fn save_as_dialog_confirms_joined_path() {
    let dir = std::env::temp_dir();
    let mut d = SaveAsDialog::new(dir.clone(), "notes.txt".into(), None);
    // Focus starts on the name field, so Enter submits the cwd-joined path.
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::EditorSaveAs(p)) => assert_eq!(p, dir.join("notes.txt")),
        _ => panic!("expected an EditorSaveAs submit"),
    }
    // An empty name refuses to submit.
    let mut d = SaveAsDialog::new(dir, "   ".into(), None);
    assert!(matches!(d.handle_key(key(KeyCode::Enter)), DialogResult::None));
}

#[test]
fn compare_dialog_selects_mode() {
    // Default focus is Quick; Enter submits it.
    let mut d = CompareDialog::new();
    assert!(matches!(
        d.handle_key(key(KeyCode::Enter)),
        DialogResult::Submit(Submit::CompareDirs(CompareMode::Quick))
    ));
    // Hotkeys pick a mode directly.
    assert!(matches!(
        d.handle_key(key(KeyCode::Char('s'))),
        DialogResult::Submit(Submit::CompareDirs(CompareMode::Size))
    ));
    assert!(matches!(
        d.handle_key(key(KeyCode::Char('c'))),
        DialogResult::Submit(Submit::CompareDirs(CompareMode::Content))
    ));
    // Arrow navigation then Enter.
    let mut d = CompareDialog::new();
    d.handle_key(key(KeyCode::Right));
    d.handle_key(key(KeyCode::Right));
    assert!(matches!(
        d.handle_key(key(KeyCode::Enter)),
        DialogResult::Submit(Submit::CompareDirs(CompareMode::Content))
    ));
    assert!(matches!(d.handle_key(key(KeyCode::Esc)), DialogResult::Cancel));
}

#[test]
fn form_ok_cancel_buttons_are_keyboard_navigable() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent};
    let theme = crate::ui::theme::Theme::mc();
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);

    // The Find duplicates form has 4 fields; slot 4 = OK, slot 5 = Cancel.
    let render_has = |d: &mut FormDialog, needle: &str| {
        let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
        t.draw(|f| d.render(f, area, &theme, None)).unwrap();
        let buf = t.backend().buffer();
        let mut s = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                s.push_str(buf[(x, y)].symbol());
            }
        }
        s.contains(needle)
    };

    // Tab down onto OK → it renders highlighted, and Enter submits.
    let mut d = FormDialog::find_duplicates();
    for _ in 0..4 {
        let _ = d.handle_key(KeyEvent::from(KeyCode::Tab));
    }
    assert!(render_has(&mut d, "< OK >"), "OK should highlight when focused");
    assert!(
        matches!(d.handle_key(KeyEvent::from(KeyCode::Enter)), DialogResult::Submit(_)),
        "Enter on OK submits"
    );

    // Tab once more onto Cancel → Enter cancels.
    let mut d = FormDialog::find_duplicates();
    for _ in 0..5 {
        let _ = d.handle_key(KeyEvent::from(KeyCode::Tab));
    }
    assert!(render_has(&mut d, "< Cancel >"), "Cancel should highlight when focused");
    assert!(
        matches!(d.handle_key(KeyEvent::from(KeyCode::Enter)), DialogResult::Cancel),
        "Enter on Cancel cancels"
    );

    // Left/Right toggles between the two buttons.
    let mut d = FormDialog::find_duplicates();
    for _ in 0..4 {
        let _ = d.handle_key(KeyEvent::from(KeyCode::Tab));
    } // OK
    let _ = d.handle_key(KeyEvent::from(KeyCode::Right));
    assert!(render_has(&mut d, "< Cancel >"), "Right moves OK→Cancel");
    let _ = d.handle_key(KeyEvent::from(KeyCode::Left));
    assert!(render_has(&mut d, "< OK >"), "Left moves Cancel→OK");
}

/// Render a form into an 80x24 buffer and return its text, one line per row.
fn render_form(d: &mut FormDialog) -> String {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let theme = crate::ui::theme::Theme::default();
    let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
    t.draw(|f| d.render(f, Rect::new(0, 0, 80, 24), &theme, None)).unwrap();
    let buf = t.backend().buffer();
    let mut s = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            s.push_str(buf[(x, y)].symbol());
        }
        s.push('\n');
    }
    s
}

#[test]
fn the_settings_help_text_continues_the_dialog_background_ramp() {
    // A theme may frame its dialogs in a color of their own. The divider over the
    // Settings help text belongs to that frame and runs the width of the box,
    // cutting the dialog's background in two — and the help text below it used
    // to start the ramp over.
    use crate::ui::theme::{GradientDir, GradientSpec, Theme};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;
    let mut spec = crate::ui::theme::active_specs().into_iter().next().unwrap();
    spec.dialog_bg = Color::Rgb(0, 0, 0);
    spec.dialog_border_bg = Color::Rgb(0, 0, 200);
    spec.gradients = Default::default();
    spec.gradients.dialog_bg = Some(GradientSpec {
        direction: GradientDir::Vertical,
        ..GradientSpec::new(Color::Rgb(255, 255, 255))
    });
    let theme = Theme::from_spec(&spec, true);
    let mut d = FormDialog::settings(&crate::config::Config::default(), true);
    let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
    t.draw(|f| {
        crate::ui::gradient::reset();
        d.render(f, f.area(), &theme, None);
        let area = f.area();
        crate::ui::gradient::apply(f, area, &theme);
    })
    .unwrap();
    let b = t.backend().buffer();
    let (x, divider) = (0..24u16)
        .flat_map(|y| (0..80u16).map(move |x| (x, y)))
        .find(|&(x, y)| b[(x, y)].symbol() == "├")
        .expect("the help divider");
    let shade = |y| match b[(x + 2, y)].bg {
        Color::Rgb(r, _, _) => r,
        c => panic!("row {y} is not ramped: {c:?}"),
    };
    let (above, below) = (shade(divider - 1), shade(divider + 1));
    assert!(below > above, "the ramp runs on under the divider: {above} above, {below} below");
}

#[test]
fn settings_dialog_renders_the_tab_strip_and_only_the_active_page() {
    let cfg = crate::config::Config::default();
    let mut d = FormDialog::settings(&cfg, true);
    let s = render_form(&mut d);

    // Every tab title sits on the strip, the first interior row.
    let rect = d.outer_rect(Rect::new(0, 0, 80, 24));
    let strip = s.lines().nth(rect.y as usize + 1).expect("the strip row");
    for tab in ["Appearance", "Panels", "Programs", "Confirmations", "Language", "Terminal"] {
        assert!(strip.contains(tab), "the tab strip should show '{tab}': {strip}");
    }
    // The program version is shown in the dialog title bar.
    assert!(s.contains(env!("CARGO_PKG_VERSION")), "settings should show the program version");
    // The first tab's group boxes and fields are drawn…
    for text in ["Display", "Screensaver", "Theme", "Nerd Font symbols", "Screensaver style"] {
        assert!(s.contains(text), "the Appearance tab should show '{text}'");
    }
    // …and no other tab's.
    for text in ["External editor", "Confirm delete", "Reshape RTL text", "Graphics"] {
        assert!(!s.contains(text), "'{text}' belongs to another tab");
    }

    let mut d = FormDialog::settings(&cfg, true).on_tab(SettingsTab::Programs);
    let s = render_form(&mut d);
    assert!(s.contains("Shell (blank = auto-detect)"), "the Programs tab shows the shell");
    assert!(s.contains("Command history size (0 = off)"));
    assert!(!s.contains("Nerd Font symbols"), "and hides the Appearance fields");
}

#[test]
fn the_terminal_tab_holds_the_console_scrollback_setting() {
    let cfg = crate::config::Config::default();
    let mut d = FormDialog::settings(&cfg, true).on_tab(SettingsTab::Terminal);
    let s = render_form(&mut d);
    assert!(s.contains("Console scrollback lines (0 = off)"));
    assert!(s.contains("2000"), "it shows the default size");
    assert!(!s.contains("Command history size"), "and not the Programs fields");
}

#[test]
fn form_ok_button_click_submits_over_a_focused_choice_field() {
    use ratatui::layout::Rect;
    let cfg = crate::config::Config::default();
    let area = Rect::new(0, 0, 80, 24);
    // Settings' first field (the default focus) is the Theme *Choice*: a bare
    // Enter there opens its dropdown. A mouse click on OK must still submit the
    // form rather than acting on that field. The box geometry comes from the
    // dialog itself, so adding a settings field doesn't invalidate the test.
    let rect = FormDialog::settings(&cfg, true).outer_rect(area);
    let (x, y, w) = (rect.x, rect.y, rect.width);
    let button_row = y + rect.height - 2;

    let mut dlg = Dialog::Form(FormDialog::settings(&cfg, true));
    match dlg.handle_click(area, x + 5, button_row) {
        DialogResult::Submit(Submit::Settings(_)) => {}
        _ => panic!("clicking OK should submit the settings form"),
    }

    // A click on the Cancel (right) half cancels.
    let mut dlg = Dialog::Form(FormDialog::settings(&cfg, true));
    assert!(matches!(dlg.handle_click(area, x + w - 5, button_row), DialogResult::Cancel));

    // A click that isn't on the button row leaves the dialog open (here, the
    // Theme choice row, below the tab strip and its box's top border) — it must
    // not submit or cancel.
    let mut dlg = Dialog::Form(FormDialog::settings(&cfg, true));
    assert!(matches!(dlg.handle_click(area, x + 5, y + 4), DialogResult::None));
}

#[test]
fn checksum_form_submits_algorithm_and_comparison() {
    use crate::util::checksum::ChecksumKind;
    // The form defaults to SHA-256 with no comparison; the file name is in the title.
    let mut d = FormDialog::checksum(VfsPath::local("/tmp/image.iso"));
    assert!(d.title.contains("image.iso"), "the file name is shown in the title");
    // Choose MD5 (Algorithm is the first field): Enter opens the dropdown, Up
    // moves from SHA-256 (idx 3) toward the top; two Ups land on MD5 (idx 1).
    d.handle_key(key(KeyCode::Enter));
    d.handle_key(key(KeyCode::Up));
    d.handle_key(key(KeyCode::Up));
    d.handle_key(key(KeyCode::Enter)); // pick MD5, closes the dropdown
    // Tab to the comparison field and type an expected digest.
    d.handle_key(key(KeyCode::Tab));
    for c in "abc123".chars() {
        d.handle_key(key(KeyCode::Char(c)));
    }
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Checksum { path, kind, expected }) => {
            assert_eq!(path.file_name(), "image.iso");
            assert_eq!(kind, ChecksumKind::Md5);
            assert_eq!(expected, "abc123");
        }
        _ => panic!("expected a Checksum submit"),
    }
}

#[test]
fn checksum_result_dialog_shows_verdict_and_digest() {
    use crate::util::checksum::{ChecksumKind, ChecksumReport, normalize_expected};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let theme = crate::ui::theme::Theme::mc();
    let area = Rect::new(0, 0, 90, 24);
    let dump = |t: &Terminal<TestBackend>| {
        let b = t.backend().buffer();
        let mut s = String::new();
        for y in 0..b.area.height {
            for x in 0..b.area.width {
                s.push_str(b[(x, y)].symbol());
            }
        }
        s
    };
    let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    // A matching comparison → a green ✓ MATCH verdict, and the digest is shown.
    let mut d = Dialog::ChecksumResult(ChecksumResultDialog::new(ChecksumReport {
        kind: ChecksumKind::Sha256,
        name: "abc.txt".into(),
        digest: digest.into(),
        expected: normalize_expected(&digest.to_uppercase()),
    }));
    let mut t = Terminal::new(TestBackend::new(90, 24)).unwrap();
    t.draw(|f| d.render(f, area, &theme, None)).unwrap();
    let s = dump(&t);
    assert!(s.contains("abc.txt"), "file name shown");
    assert!(s.contains("SHA-256"), "algorithm shown");
    assert!(s.contains(digest), "computed digest shown");
    assert!(s.contains("MATCH"), "match verdict shown");

    // A wrong comparison → a ✗ MISMATCH verdict plus the expected value.
    let mut d = Dialog::ChecksumResult(ChecksumResultDialog::new(ChecksumReport {
        kind: ChecksumKind::Sha256,
        name: "abc.txt".into(),
        digest: digest.into(),
        expected: normalize_expected("deadbeef"),
    }));
    t.draw(|f| d.render(f, area, &theme, None)).unwrap();
    let s = dump(&t);
    assert!(s.contains("MISMATCH"), "mismatch verdict shown");
    assert!(s.contains("deadbeef"), "expected value shown on mismatch");

    // No comparison supplied → the digest is shown but no verdict.
    let mut d = Dialog::ChecksumResult(ChecksumResultDialog::new(ChecksumReport {
        kind: ChecksumKind::Sha256,
        name: "abc.txt".into(),
        digest: digest.into(),
        expected: None,
    }));
    t.draw(|f| d.render(f, area, &theme, None)).unwrap();
    let s = dump(&t);
    assert!(s.contains(digest), "digest shown without a comparison");
    assert!(!s.contains("MATCH"), "no verdict without a comparison");

    // The dialog is dismissed only via its OK button, not by any key or click.
    let find = |t: &Terminal<TestBackend>, needle: &str| -> Option<(u16, u16)> {
        let b = t.backend().buffer();
        for y in 0..b.area.height {
            let mut rowtext = String::new();
            for x in 0..b.area.width {
                rowtext.push_str(b[(x, y)].symbol());
            }
            if let Some(byte) = rowtext.find(needle) {
                return Some((rowtext[..byte].chars().count() as u16, y));
            }
        }
        None
    };
    // A non-activating key does nothing; Enter (or Esc) closes.
    assert!(matches!(d.handle_key(key(KeyCode::Char('x'))), DialogResult::None));
    assert!(matches!(d.handle_key(key(KeyCode::Esc)), DialogResult::Cancel));
    assert!(matches!(d.handle_key(key(KeyCode::Enter)), DialogResult::Cancel));
    // A click off the button is ignored; a click on it closes.
    assert!(matches!(d.handle_click(area, 0, 0), DialogResult::None));
    let (ok_col, ok_row) = find(&t, "OK").expect("OK button rendered");
    assert!(matches!(d.handle_click(area, ok_col, ok_row), DialogResult::Cancel));
}

#[test]
fn graphical_buttons_paint_and_stay_clickable() {
    use crate::ui::graphics::Gfx;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let theme = crate::ui::theme::Theme::mc();
    let area = Rect::new(0, 0, 80, 24);
    let mut gfx = Gfx::test_halfblocks();

    // A Yes/No confirmation rendered through the graphics path.
    let mut d = Dialog::Confirm(ConfirmDialog::delete(vec![VfsPath::local("/tmp/a")]));
    let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
    t.draw(|f| d.render(f, area, &theme, Some(&mut gfx))).unwrap();

    let image_cells = {
        let b = t.backend().buffer();
        (0..b.area.height)
            .flat_map(|y| (0..b.area.width).map(move |x| (x, y)))
            .filter(|&(x, y)| matches!(b[(x, y)].symbol(), "\u{2580}" | "\u{2584}"))
            .count()
    };
    // The whole button (chrome + baked label) paints as graphics (half-block
    // image cells); the label is baked into the pixels, not cell text, so it
    // survives every graphics protocol.
    assert!(image_cells > 0, "graphical buttons should paint image cells");

    // Hit zones are unchanged by the graphics path: the Yes button (first button,
    // centered on the last-but-one interior row of the centered 54×7 box) still
    // submits. Box: centered(80×24,54,7) → x=13,y=8; button row y=13; Yes at x≈32.
    assert!(
        matches!(d.handle_click(area, 34, 13), DialogResult::Submit(Submit::Delete(_))),
        "clicking the graphical Yes button still submits the delete"
    );
}

#[test]
fn an_open_dropdown_turns_the_graphical_buttons_into_text() {
    use crate::ui::graphics::{Gfx, Slot};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let theme = crate::ui::theme::Theme::mc();
    let area = Rect::new(0, 0, 80, 24);
    // Renders `d` through a fresh graphics context and reports whether a button
    // image was drawn. Asked of the context rather than read off the cells: a
    // dropdown drawn afterwards overwrites the image's cells in the buffer, while
    // a real terminal goes on showing the image on top of them.
    let draws_button_images = |d: &mut FormDialog| {
        let mut gfx = Gfx::test_halfblocks();
        let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
        t.draw(|f| d.render(f, area, &theme, Some(&mut gfx))).unwrap();
        (0..2).any(|i| gfx.cached_sig(Slot::Button(i)).is_some())
    };

    // A Choice field's dropdown (the Settings theme list is one of these).
    let mut d = FormDialog::format("/dev/sdb1".into());
    assert!(draws_button_images(&mut d), "closed, the buttons are graphical");
    d.handle_key(key(KeyCode::Enter)); // open the Filesystem dropdown
    assert!(!draws_button_images(&mut d), "a Choice dropdown is open: no images over it");
    d.handle_key(key(KeyCode::Esc)); // close it again
    assert!(draws_button_images(&mut d), "closed again, the graphical buttons return");

    // The connect form's recent-servers dropdown.
    let history = vec![RemoteHistoryEntry {
        protocol: "sftp".into(),
        host: "a.example".into(),
        port: 22,
        user: "alice".into(),
        path: "/srv".into(),
        passive: true,
        key_file: String::new(),
    }];
    let mut d = FormDialog::connect(Protocol::Sftp, 1, history);
    assert!(draws_button_images(&mut d), "closed, the buttons are graphical");
    d.handle_key(key(KeyCode::Down)); // open the recent-servers dropdown
    assert!(!draws_button_images(&mut d), "the history dropdown is open: no images over it");
}

#[test]
fn button_labels_fall_back_to_text_for_unrenderable_scripts() {
    use super::widgets::all_renderable;
    // Scripts the bundled graphics font covers → graphical buttons.
    assert!(all_renderable(&["OK", "Cancel"]));
    assert!(all_renderable(&["ОК", "Отмена"])); // Russian (Cyrillic)
    assert!(all_renderable(&["Άκυρο"])); // Greek
    // Scripts it doesn't cover → the row falls back to regular text buttons, so
    // the terminal font renders them (no baked "tofu" boxes).
    assert!(!all_renderable(&["موافق", "إلغاء"])); // Arabic (ar.toml OK/Cancel)
    assert!(!all_renderable(&["キャンセル"])); // Japanese (ja.toml Cancel)
    assert!(!all_renderable(&["OK", "取消"])); // any unsupported member fails the row
}

#[test]
fn find_dialog_mouse_toggles_focuses_and_submits() {
    // Box: centered(80x24, 66, 15) → x=7, y=4; inner_x=8, inner.y=5; half=32.
    // Rows within: fields at 6/9/11, checkbox rows at 13/14/15, a blank spacer
    // at 16, and OK/Cancel at 17.
    let area = Rect::new(0, 0, 80, 24);
    let mut d = FindDialog::new("/tmp".into());
    // "Find recursively" (row 13, left half) toggles off; "Case sensitive"
    // (row 13, right half) toggles on.
    assert!(matches!(d.handle_click(area, 12, 13), DialogResult::None));
    assert!(matches!(d.handle_click(area, 50, 13), DialogResult::None));
    // The spacer row above the buttons is inert.
    assert!(matches!(d.handle_click(area, 20, 16), DialogResult::None));
    // Clicking OK (left half of the button row) submits with the updated flags.
    match d.handle_click(area, 20, 17) {
        DialogResult::Submit(Submit::Find(p)) => {
            assert!(!p.recursive, "recursively was unchecked by the click");
            assert!(p.case_sensitive, "case-sensitive was checked by the click");
            assert_eq!(p.file_name, "*");
        }
        _ => panic!("clicking OK should submit a Find"),
    }
    // The right half of the button row cancels; a click outside does nothing.
    let mut d = FindDialog::new("/tmp".into());
    assert!(matches!(d.handle_click(area, 60, 17), DialogResult::Cancel));
    assert!(matches!(d.handle_click(area, 0, 0), DialogResult::None));
    // Clicking the Content field (row 11) focuses it, so typing edits `content`.
    let mut d = FindDialog::new("/tmp".into());
    assert!(matches!(d.handle_click(area, 20, 11), DialogResult::None));
    d.handle_key(key(KeyCode::Char('x')));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Find(p)) => assert_eq!(p.content, "x"),
        _ => panic!("expected a Find submit"),
    }
}

#[test]
fn find_dialog_toggles_the_content_regex_box() {
    // The third checkbox row (screen row 15) holds "Content is a regular
    // expression" alone in the left half; the right half of that row is inert.
    let area = Rect::new(0, 0, 80, 24);
    let mut d = FindDialog::new("/tmp".into());
    assert!(matches!(d.handle_click(area, 12, 15), DialogResult::None));
    match d.handle_click(area, 20, 17) {
        DialogResult::Submit(Submit::Find(p)) => assert!(p.regex_content, "the click set it"),
        _ => panic!("clicking OK should submit a Find"),
    }
    // The empty right half of that row toggles nothing.
    let mut d = FindDialog::new("/tmp".into());
    assert!(matches!(d.handle_click(area, 50, 15), DialogResult::None));
    match d.handle_click(area, 20, 17) {
        DialogResult::Submit(Submit::Find(p)) => assert!(!p.regex_content, "still off"),
        _ => panic!("clicking OK should submit a Find"),
    }
    // It is also reachable by keyboard: focus starts on the file-name field (1),
    // so six Tabs land on the last checkbox (7).
    let mut d = FindDialog::new("/tmp".into());
    for _ in 0..6 {
        d.handle_key(key(KeyCode::Tab));
    }
    d.handle_key(key(KeyCode::Char(' ')));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Find(p)) => assert!(p.regex_content, "Space toggled it"),
        _ => panic!("expected a Find submit"),
    }
}

// --- Mouse controls for the form / select / user-menu / search dialogs ------

#[test]
fn chmod_form_mouse_toggles_bits_and_submits() {
    // 80x24 → chmod (10 fields) box is 60x14 centered at {10,5}; inner {11,6,…}.
    let area = Rect::new(0, 0, 80, 24);
    let mut dlg = Dialog::Form(FormDialog::chmod(vec![VfsPath::local("/tmp/f")], 0));
    // Click "Owner read (400)" (row 6) and "Owner exec (100)" (row 8).
    assert!(matches!(dlg.handle_click(area, 14, 6), DialogResult::None));
    assert!(matches!(dlg.handle_click(area, 14, 8), DialogResult::None));
    // Click OK (button row y=17, left half).
    match dlg.handle_click(area, 20, 17) {
        DialogResult::Submit(Submit::Chmod(_, mode, recurse)) => {
            assert_eq!(mode, 0o500, "clicked bits 400 | 100");
            assert!(!recurse);
        }
        _ => panic!("clicking OK should submit the chmod form"),
    }
}

#[test]
fn chown_form_mouse_focuses_the_clicked_text_field() {
    let area = Rect::new(0, 0, 80, 24);
    // chown has 3 fields (Owner text, Group text, Recurse check); box 60x7 at
    // {10,8}; inner.y = 9, so Group is the second field row (y=10).
    let mut dlg = Dialog::Form(FormDialog::chown(
        vec![VfsPath::local("/tmp/f")],
        String::new(),
        String::new(),
    ));
    assert!(matches!(dlg.handle_click(area, 40, 10), DialogResult::None));
    // Typing now goes to the focused Group field, not Owner.
    for c in "staff".chars() {
        dlg.handle_key(key(KeyCode::Char(c)));
    }
    // Click OK (button row y = 8 + 7 - 2 = 13, left half).
    match dlg.handle_click(area, 20, 13) {
        DialogResult::Submit(Submit::Chown(_, owner, group, _)) => {
            assert_eq!(owner, "", "owner stayed empty");
            assert_eq!(group, "staff", "the click focused the Group field");
        }
        _ => panic!("clicking OK should submit the chown form"),
    }
}

#[test]
fn settings_form_mouse_toggles_checkboxes_on_the_active_tab() {
    // Rows are counted from the box's top border: the tab strip is the first
    // interior row (+1), a blank row follows, and the page's first group box
    // starts at +3, so its fields run from +4. On Appearance the Display box
    // holds Theme, Animations, Nerd Font symbols, System status widget and Always
    // show the menu bar; on Terminal the Capabilities box holds Graphics and Truecolor.
    let area = Rect::new(0, 0, 80, 24);
    let cfg = crate::config::Config::default();
    let mut dlg = Dialog::Form(FormDialog::settings(&cfg, true)); // truecolor starts on
    let Dialog::Form(d) = &dlg else { unreachable!() };
    let rect = d.outer_rect(area);
    let field_row = |n: u16| rect.y + 4 + n;
    assert!(matches!(dlg.handle_click(area, 10, field_row(1)), DialogResult::None)); // Animations
    assert!(matches!(dlg.handle_click(area, 10, field_row(2)), DialogResult::None)); // Nerd Font
    // " Terminal " is the last title on the strip, at x=58..67.
    assert!(matches!(dlg.handle_click(area, 60, rect.y + 1), DialogResult::None));
    let Dialog::Form(d) = &dlg else { unreachable!() };
    assert_eq!(d.settings_tab(), Some(SettingsTab::Terminal), "clicking a tab shows it");
    assert!(matches!(dlg.handle_click(area, 10, field_row(1)), DialogResult::None)); // Truecolor
    // Click OK: the button row is the box's last interior row.
    match dlg.handle_click(area, 10, rect.y + rect.height - 2) {
        DialogResult::Submit(Submit::Settings(v)) => {
            assert!(v.animation, "clicking the checkbox turned animations on");
            assert!(v.nerd_font, "clicking the checkbox turned Nerd Font symbols on");
            assert!(!v.truecolor, "clicking the checkbox on the second tab turned truecolor off");
            // The same rows on the tab that was hidden were never hit.
            assert_eq!(v.system_status, cfg.system_status);
            assert_eq!(v.viewer, cfg.viewer);
        }
        _ => panic!("clicking OK should submit the settings form"),
    }
}

/// The foot of the Settings dialog describes whatever has focus: the setting,
/// the tab strip or a button. The text follows the focus as it moves.
#[test]
fn settings_dialog_describes_the_focused_setting() {
    let cfg = crate::config::Config::default();
    let flat = |s: String| s.split_whitespace().collect::<Vec<_>>().join(" ");

    let mut d = FormDialog::settings(&cfg, true).on_tab(SettingsTab::Panels);
    // Tab from Brief view columns down to Auto-refresh panels.
    for _ in 0..5 {
        d.handle_key(key(KeyCode::Tab));
    }
    let screen = render_form(&mut d);
    assert!(
        flat(screen.clone()).contains("Re-read a panel by itself"),
        "the focused setting is described: {screen}"
    );
    assert!(!screen.contains("Make the 3D view light up"), "only the focused one");

    d.handle_key(key(KeyCode::Tab));
    let screen = flat(render_form(&mut d));
    assert!(screen.contains("Make the 3D view light up"), "the text follows the focus");

    // The tab strip and the buttons have descriptions of their own.
    let mut d = FormDialog::settings(&cfg, true);
    d.handle_key(key(KeyCode::BackTab));
    assert!(flat(render_form(&mut d)).contains("switch tabs from anywhere"));
    d.handle_key(key(KeyCode::BackTab));
    assert!(flat(render_form(&mut d)).contains("without saving anything"));

    // Other forms keep their layout: no description block.
    let mut chmod = FormDialog::chmod(vec![VfsPath::local("/tmp/x")], 0o644);
    assert!(!render_form(&mut chmod).contains('├'), "untabbed forms get no divider");
}

#[test]
fn select_dialog_mouse_ticks_boxes_and_submits() {
    // 80x24 → box 54x8 at {13,8}; inner {14,9,52,6}. Checkboxes at 11/12, a blank
    // spacer at 13, and OK/Cancel at 14.
    let area = Rect::new(0, 0, 80, 24);
    let mut dlg = Dialog::Select(SelectDialog::new(true));
    // "Files only" checkbox (row 11, left half) toggles on.
    assert!(matches!(dlg.handle_click(area, 16, 11), DialogResult::None));
    // "Using shell patterns" (row 12) toggles off.
    assert!(matches!(dlg.handle_click(area, 16, 12), DialogResult::None));
    // The spacer row above the buttons is inert.
    assert!(matches!(dlg.handle_click(area, 16, 13), DialogResult::None));
    // OK button (row 14, left half) submits.
    match dlg.handle_click(area, 16, 14) {
        DialogResult::Submit(Submit::Select {
            select,
            pattern,
            files_only,
            case_sensitive,
            shell,
        }) => {
            assert!(select);
            assert_eq!(pattern, "*");
            assert!(files_only, "click ticked Files only");
            assert!(case_sensitive, "unchanged");
            assert!(!shell, "click unticked shell patterns");
        }
        _ => panic!("clicking OK should submit the Select form"),
    }
    // The right half of the button row cancels.
    let mut dlg = Dialog::Select(SelectDialog::new(false));
    assert!(matches!(dlg.handle_click(area, 60, 14), DialogResult::Cancel));
}

#[test]
fn user_menu_mouse_click_activates_entry() {
    use crate::usermenu::UserMenuEntry;
    let entries = vec![
        UserMenuEntry {
            hotkey: 'a',
            title: "Alpha".into(),
            command: "echo a".into(),
            ..Default::default()
        },
        UserMenuEntry {
            hotkey: 'b',
            title: "Beta".into(),
            command: "echo b".into(),
            ..Default::default()
        },
        UserMenuEntry {
            hotkey: 'c',
            title: "Gamma".into(),
            command: "echo c".into(),
            ..Default::default()
        },
    ];
    // 80x24 → box 64x5 at {8,9}; inner.y = 10, so entry 1 is at row 11.
    let area = Rect::new(0, 0, 80, 24);
    let mut dlg = Dialog::UserMenu(UserMenuDialog::with_cursor(entries, 0));
    match dlg.handle_click(area, 20, 11) {
        DialogResult::Submit(Submit::UserCommand(cmd)) => assert_eq!(cmd, "echo b"),
        _ => panic!("clicking an entry should run it"),
    }
    // A click below the list does nothing.
    let mut dlg = Dialog::UserMenu(UserMenuDialog::with_cursor(
        vec![UserMenuEntry {
            hotkey: 'a',
            title: "Alpha".into(),
            command: "echo a".into(),
            ..Default::default()
        }],
        0,
    ));
    assert!(matches!(dlg.handle_click(area, 20, 23), DialogResult::None));
}

#[test]
fn search_replace_mouse_toggles_option_and_mode() {
    // 80x24, non-replace → box 64x12 at {8,6}; inner {9,7,62,10}. Options start
    // at inner.y+3 = 10: "Case sensitive" checkbox is the right half of that row.
    let area = Rect::new(0, 0, 80, 24);
    let mut dlg = Dialog::SearchReplace(SearchReplaceDialog::new(false, "x".into(), String::new()));
    // Right-half of the first options row ticks "Case sensitive".
    assert!(matches!(dlg.handle_click(area, 45, 10), DialogResult::None));
    // Left-half of the second options row selects the "Regular expression" mode.
    assert!(matches!(dlg.handle_click(area, 12, 11), DialogResult::None));
    match dlg.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::SearchReplace(p)) => {
            assert!(p.case_sensitive, "click ticked Case sensitive");
            assert!(p.regex, "click selected the Regular expression mode");
            assert_eq!(p.search, "x");
        }
        _ => panic!("Enter should submit the search"),
    }
}

#[test]
fn input_dialog_mouse_positions_the_caret() {
    // 80x24 → box 60x7 at {10,8}; inner {11,9,…}; the field is on row inner.y+1=10.
    let area = Rect::new(0, 0, 80, 24);
    let mut dlg = Dialog::Input(InputDialog::new("t", "p", "hello", InputPurpose::MkDir));
    // Click at column 15 → char offset 4 (between the two l's), dropping select-all.
    assert!(matches!(dlg.handle_click(area, 15, 10), DialogResult::None));
    dlg.handle_key(key(KeyCode::Char('X')));
    if let Dialog::Input(d) = &dlg {
        assert_eq!(d.buffer, "hellXo", "the click placed the caret at offset 4");
    } else {
        panic!("still an input dialog");
    }
}

#[test]
fn busy_dialog_is_only_cancellable_when_marked() {
    // A plain spinner (e.g. a disk format) swallows Esc so it can't be interrupted.
    let plain = BusyDialog::new("Working", "Formatting…");
    assert!(matches!(plain.handle_key(key(KeyCode::Esc)), DialogResult::None));

    // A cancellable one (git network op / sync planning) reports Cancel on Esc,
    // which the app turns into aborting the task. Other keys are still ignored.
    let abortable = BusyDialog::new("Git", "Running git pull…").cancellable();
    assert!(matches!(abortable.handle_key(key(KeyCode::Esc)), DialogResult::Cancel));
    assert!(matches!(abortable.handle_key(key(KeyCode::Enter)), DialogResult::None));
    assert!(matches!(abortable.handle_key(key(KeyCode::Char('q'))), DialogResult::None));
}

/// The Settings and editor-options forms draw their fields in titled groups
/// whose sizes are declared separately from the fields themselves. Nothing in
/// the type system ties the two together, so a row added to one and not the
/// other mis-lays-out the dialog silently — this catches that.
#[test]
fn settings_group_counts_match_the_field_counts() {
    let cfg = crate::config::Config::default();
    let d = FormDialog::settings(&cfg, true);
    assert_eq!(
        d.group_field_total(),
        Some(d.form.field_count()),
        "SETTINGS_PAGES counts must sum to the number of settings fields"
    );
    // Every tab is reachable, and names the page it opens.
    for tab in [
        SettingsTab::Appearance,
        SettingsTab::Panels,
        SettingsTab::Programs,
        SettingsTab::Confirmations,
        SettingsTab::Language,
        SettingsTab::Terminal,
    ] {
        let d = FormDialog::settings(&cfg, true).on_tab(tab);
        assert_eq!(d.settings_tab(), Some(tab));
    }

    let d = FormDialog::editor_options(&crate::config::EditorOptions::default());
    assert_eq!(
        d.group_field_total(),
        Some(d.form.field_count()),
        "EDITOR_OPTION_GROUPS counts must sum to the number of editor-option fields"
    );
    let rect = d.outer_rect(Rect::new(0, 0, 80, 24));
    assert!(rect.height <= 24, "the editor options need {} rows of 24", rect.height);
}

/// The Settings box has to fit a classic 80x24 terminal. If a field or group is
/// added and it overflows, `centered` clips the bottom and the OK/Cancel row
/// silently becomes unclickable — so this pins the fit, for every tab.
#[test]
fn the_settings_dialog_still_fits_an_80x24_terminal() {
    let area = Rect::new(0, 0, 80, 24);
    let cfg = crate::config::Config::default();
    let rect = FormDialog::settings(&cfg, true).outer_rect(area);
    assert!(
        rect.height <= area.height - 2,
        "the Settings dialog needs {} rows of {} — keep some slack by moving the \
         new setting to a shorter tab, or giving it a tab of its own",
        rect.height,
        area.height
    );
    // And the button row must land inside the box that actually gets drawn.
    assert!(rect.y + rect.height <= area.y + area.height);
    // Sized for the tallest page, so switching tabs never resizes the box.
    let tab = FormDialog::settings(&cfg, true).on_tab(SettingsTab::Language).outer_rect(area);
    assert_eq!(tab, rect, "every tab shares one box");
    // Wide enough for every English tab title on one strip, and for the longest
    // row a chooser can produce — in German, "Design: Midnight Commander Dark ▾".
    assert!(rect.width >= 74, "the settings box needs to be wide enough, got {}", rect.width);
}

/// The submit reads every setting back by its label, so a label typo between the
/// constructor and the reader panics — and this submits every one of them. Each
/// value differs from its default, so a field handing its value to a
/// neighbour shows up too.
#[test]
fn the_settings_form_round_trips_every_value() {
    use crate::config::{Config, SaverKind, Space3dStyle, ThumbSize};
    let d = Config::default();
    let theme = crate::ui::theme::palette_names()
        .into_iter()
        .find(|t| *t != d.theme)
        .expect("a second theme");
    let cfg = Config {
        theme: theme.clone(),
        animation: !d.animation,
        nerd_font: !d.nerd_font,
        system_status: !d.system_status,
        menu_bar: !d.menu_bar,
        screensaver_minutes: 15,
        screensaver: SaverKind::Pipes,
        brief_columns: 4,
        thumb_size: ThumbSize::Large,
        space3d_style: Space3dStyle::Fsn,
        audio_display: crate::config::AudioDisplay::Waveform,
        audio_autoplay: !d.audio_autoplay,
        auto_refresh: !d.auto_refresh,
        space3d_activity: !d.space3d_activity,
        details_activity: !d.details_activity,
        lynx_navigation: !d.lynx_navigation,
        editor: "vim".into(),
        viewer: "less".into(),
        use_internal_viewer: !d.use_internal_viewer,
        use_internal_editor: !d.use_internal_editor,
        command_prompt: !d.command_prompt,
        shell: "/bin/fish".into(),
        command_history_max: 250,
        shell_scrollback: 3000,
        confirm_delete: !d.confirm_delete,
        confirm_overwrite: !d.confirm_overwrite,
        confirm_execute: !d.confirm_execute,
        confirm_unmount: !d.confirm_unmount,
        confirm_exit: !d.confirm_exit,
        use_trash: !d.use_trash,
        reshape_rtl: !d.reshape_rtl,
        graphics: "sixel".into(),
        strip_trailing_spaces: !d.strip_trailing_spaces,
        ..Config::default()
    };
    let area = Rect::new(0, 0, 80, 24);
    let mut dlg = Dialog::Form(FormDialog::settings(&cfg, false));
    let Dialog::Form(f) = &dlg else { unreachable!() };
    let rect = f.outer_rect(area);
    match dlg.handle_click(area, rect.x + 5, rect.y + rect.height - 2) {
        DialogResult::Submit(Submit::Settings(v)) => {
            assert_eq!(v.theme, theme);
            assert_eq!(v.animation, cfg.animation);
            assert_eq!(v.nerd_font, cfg.nerd_font);
            assert_eq!(v.system_status, cfg.system_status);
            assert_eq!(v.menu_bar, cfg.menu_bar);
            assert_eq!((v.screensaver_minutes, v.screensaver), (15, SaverKind::Pipes));
            assert_eq!(v.brief_columns, 4);
            assert_eq!(v.thumb_size, ThumbSize::Large);
            assert_eq!(v.space3d_style, Space3dStyle::Fsn);
            assert_eq!(v.audio_display, crate::config::AudioDisplay::Waveform);
            assert_eq!(v.audio_autoplay, cfg.audio_autoplay);
            assert_eq!(v.auto_refresh, cfg.auto_refresh);
            assert_eq!(v.space3d_activity, cfg.space3d_activity);
            assert_eq!(v.details_activity, cfg.details_activity);
            assert_eq!(v.lynx_navigation, cfg.lynx_navigation);
            assert_eq!((v.editor.as_str(), v.viewer.as_str()), ("vim", "less"));
            assert_eq!(v.use_internal_viewer, cfg.use_internal_viewer);
            assert_eq!(v.use_internal_editor, cfg.use_internal_editor);
            assert_eq!(v.command_prompt, cfg.command_prompt);
            assert_eq!(v.shell, "/bin/fish");
            assert_eq!(v.command_history_max, Some(250));
            assert_eq!(v.shell_scrollback, Some(3000));
            assert_eq!(v.confirm_delete, cfg.confirm_delete);
            assert_eq!(v.confirm_overwrite, cfg.confirm_overwrite);
            assert_eq!(v.confirm_execute, cfg.confirm_execute);
            assert_eq!(v.confirm_unmount, cfg.confirm_unmount);
            assert_eq!(v.confirm_exit, cfg.confirm_exit);
            assert_eq!(v.use_trash, cfg.use_trash);
            // The active language is global state, so it stays English here.
            assert_eq!(v.language, crate::l10n::active_name());
            assert_eq!(v.reshape_rtl, cfg.reshape_rtl);
            assert_eq!(v.graphics, "sixel");
            assert!(!v.truecolor, "the form gives back the truecolor it was opened with");
            assert_eq!(v.strip_trailing_spaces, cfg.strip_trailing_spaces);
        }
        _ => panic!("the settings form should submit settings"),
    }
}

/// The history size is typed, so it has to survive what people type: spaces
/// are fine, and anything that isn't a number leaves the size alone rather than
/// silently switching history off.
#[test]
fn the_settings_history_size_is_read_leniently() {
    let cfg = crate::config::Config::default();
    let submit_with = |typed: &str| {
        let mut d = FormDialog::settings(&cfg, true).on_tab(SettingsTab::Programs);
        // Tab from External editor down to the history size, the page's last field.
        for _ in 0..7 {
            d.handle_key(key(KeyCode::Tab));
        }
        for _ in 0..8 {
            d.handle_key(key(KeyCode::Backspace));
        }
        for c in typed.chars() {
            d.handle_key(key(KeyCode::Char(c)));
        }
        match d.handle_key(key(KeyCode::Enter)) {
            DialogResult::Submit(Submit::Settings(v)) => v.command_history_max,
            _ => panic!("expected a Settings submit"),
        }
    };
    assert_eq!(submit_with(" 250 "), Some(250));
    assert_eq!(submit_with("0"), Some(0));
    assert_eq!(submit_with("lots"), None);
}

/// A dialog field that opens pre-filled opens *marked*, the way the copy/rename
/// prompt already did: the first character typed replaces the whole value
/// instead of appending to it. Without this, typing `*.txt` into the
/// select-group dialog's `*` produced `**.txt`.
#[test]
fn a_prefilled_field_is_replaced_by_the_first_character_typed() {
    let mut d = SelectDialog::new(true);
    for c in "*.txt".chars() {
        d.handle_key(key(KeyCode::Char(c)));
    }
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Select { pattern, .. }) => assert_eq!(pattern, "*.txt"),
        _ => panic!("expected a Select submit"),
    }

    // The find dialog opens on its pre-filled "File name" field.
    let mut d = FindDialog::new("/tmp".into());
    for c in "*.rs".chars() {
        d.handle_key(key(KeyCode::Char(c)));
    }
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Find(p)) => {
            assert_eq!(p.file_name, "*.rs");
            assert_eq!(p.start_at, "/tmp", "the field that was not focused is untouched");
        }
        _ => panic!("expected a Find submit"),
    }

    // And so does the multi-rename mask.
    let mut d = MultiRenameDialog::new(
        vec![VfsPath::local("/tmp/a.txt")],
        "20260101".into(),
        "000000".into(),
        1,
    );
    for c in "x[C]".chars() {
        d.handle_key(key(KeyCode::Char(c)));
    }
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::MultiRename(plan)) => {
            // The mask now reads "x[C]", not "[N].[E]x[C]": with the counter
            // starting at 1 that names the one file "x1".
            assert_eq!(plan.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(), ["x1"]);
        }
        _ => panic!("expected a MultiRename submit"),
    }
}

/// The mark only ever belongs to the field the dialog opened on. Moving focus
/// drops it, so typing into a field the user tabbed to edits it rather than
/// wiping it — which matters most in the settings form, where every field
/// arrives holding a value worth keeping.
#[test]
fn the_mark_does_not_follow_the_focus_to_another_field() {
    let mut d = FindDialog::new("/tmp".into());
    // Tab off the pre-filled "File name" field and back onto it.
    d.handle_key(key(KeyCode::Tab));
    d.handle_key(key(KeyCode::BackTab));
    d.handle_key(key(KeyCode::Char('x')));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Find(p)) => {
            assert_eq!(p.file_name, "*x", "a field returned to is edited, not replaced");
        }
        _ => panic!("expected a Find submit"),
    }

    // Tabbing from the settings form's first field onto the next text field and
    // typing appends there rather than clearing it.
    let cfg = crate::config::Config {
        editor: "vim".into(),
        viewer: "less".into(),
        ..crate::config::Config::default()
    };
    // The Programs tab opens on "External editor"; one Tab moves to the viewer.
    let mut d = FormDialog::settings(&cfg, true).on_tab(SettingsTab::Programs);
    d.handle_key(key(KeyCode::Tab));
    d.handle_key(key(KeyCode::Char('x')));
    match d.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(Submit::Settings(v)) => {
            assert_eq!(v.viewer, "lessx", "a tabbed-to setting is appended to, never wiped");
            assert_eq!(v.editor, "vim", "and its neighbour is untouched");
        }
        other => panic!("expected a Settings submit, got {}", matches!(other, DialogResult::None)),
    }
}

#[test]
fn drive_dialog_volume_rows_wrap_inside_a_narrow_panel() {
    use ratatui::{Terminal, backend::TestBackend};
    let vols: Vec<crate::mount::Volume> = [
        ("backup", "/mnt/backup"),
        ("nas-media", "/mnt/nas-media"),
        ("USB-STICK", "/run/media/bob/USB-STICK"),
        ("Fedora-Workstation-Live-42", "/run/media/bob/Fedora-Workstation-Live-42"),
    ]
    .iter()
    .map(|(n, p)| crate::mount::Volume { name: (*n).into(), path: (*p).into() })
    .collect();
    let mut d = DriveDialog::new(0, vec![], None, None, vols, vec![], true);
    let theme = crate::ui::theme::Theme::mc();
    let mut t = Terminal::new(TestBackend::new(30, 24)).unwrap();
    t.draw(|f| d.render(f, f.area(), &theme, None)).unwrap();
    let b = t.backend().buffer();
    let lines: Vec<String> = (0..b.area.height)
        .map(|y| (0..b.area.width).map(|x| b[(x, y)].symbol()).collect())
        .collect();
    let screen = lines.join("\n");
    // Every volume gets a button, with a long name shortened to fit.
    assert!(screen.contains("backup"), "{screen}");
    assert!(screen.contains("nas-media"), "{screen}");
    assert!(screen.contains("USB-STICK"), "{screen}");
    assert!(screen.contains("Fedora-Workstatio~"), "{screen}");
    // Even in a 30-column panel no row spills past the box's right border.
    for line in lines.iter().filter(|l| l.contains('\u{2502}')) {
        assert_eq!(line.matches('\u{2502}').count(), 2, "row escaped the box: {line}");
    }
}

/// A device in use is never offered for formatting or flashing.
#[test]
fn a_busy_device_offers_no_format_or_flash() {
    let labels = |d: &ConfirmDialog| d.buttons.iter().map(|b| b.label.clone()).collect::<Vec<_>>();
    let free = crate::mount::BlockDevice {
        name: "sdb1".into(),
        dev: "/dev/sdb1".into(),
        ..Default::default()
    };
    let menu = ConfirmDialog::device_menu(&free);
    assert!(labels(&menu).contains(&"Format".to_string()));
    assert!(labels(&menu).contains(&"Flash image".to_string()));

    let busy = crate::mount::BlockDevice { in_use: Some("in use as swap".into()), ..free.clone() };
    let menu = ConfirmDialog::device_menu(&busy);
    assert!(
        !labels(&menu).iter().any(|l| l == "Format" || l == "Flash image"),
        "{:?}",
        labels(&menu)
    );
    assert!(menu.message.contains("in use as swap"));

    let mounted = crate::mount::BlockDevice { mountpoint: Some("/mnt".into()), ..free };
    let menu = ConfirmDialog::device_menu(&mounted);
    assert!(!labels(&menu).iter().any(|l| l == "Format" || l == "Flash image"));
}
