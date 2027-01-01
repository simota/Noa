// ── Kitty graphics (APC → image store → replies) ────────────────────

/// Build an APC Kitty graphics sequence `ESC _ G <ctrl> ; <base64(data)> ESC \`.
fn kitty_apc(ctrl: &str, data: &[u8]) -> Vec<u8> {
    let mut b64 = Vec::new();
    crate::osc::encode_base64(data, &mut b64);
    let mut out = b"\x1b_G".to_vec();
    out.extend_from_slice(ctrl.as_bytes());
    out.push(b';');
    out.extend_from_slice(&b64);
    out.extend_from_slice(b"\x1b\\");
    out
}

#[test]
fn kitty_transmit_stores_and_replies_ok() {
    let t = run(&kitty_apc("a=t,f=32,s=1,v=1,i=1", &[1, 2, 3, 4]));
    assert!(t.kitty_images.get(1).is_some());
    assert_eq!(t.pending_writes, b"\x1b_Gi=1;OK\x1b\\");
}

#[test]
fn kitty_quiet_one_suppresses_ok() {
    let t = run(&kitty_apc("a=t,f=32,s=1,v=1,i=1,q=1", &[1, 2, 3, 4]));
    assert!(t.kitty_images.get(1).is_some());
    assert!(t.pending_writes.is_empty(), "q=1 suppresses the OK reply");
}

#[test]
fn kitty_quiet_two_suppresses_errors() {
    // Bad dimensions → ENODATA, but q=2 suppresses even errors.
    let t = run(&kitty_apc("a=t,f=32,s=4,v=4,i=1,q=2", &[0; 8]));
    assert!(t.pending_writes.is_empty(), "q=2 suppresses error replies");
}

#[test]
fn kitty_no_reply_when_neither_i_nor_i_number_given() {
    let t = run(&kitty_apc("a=t,f=32,s=1,v=1", &[1, 2, 3, 4]));
    assert!(t.pending_writes.is_empty(), "i=0 and I=0 → no reply at all");
}

#[test]
fn kitty_auto_id_reply_echoes_assigned_id_and_number() {
    let t = run(&kitty_apc("a=t,f=32,s=1,v=1,I=7", &[1, 2, 3, 4]));
    // Auto-assigned id 1, number echoed.
    assert_eq!(t.pending_writes, b"\x1b_Gi=1,I=7;OK\x1b\\");
}

#[test]
fn kitty_error_reply_carries_code() {
    let t = run(&kitty_apc("a=t,f=32,s=4,v=4,i=1", &[0; 8]));
    assert_eq!(
        t.pending_writes,
        b"\x1b_Gi=1;ENODATA:data size mismatch\x1b\\"
    );
}

#[test]
fn kitty_query_validates_without_storing() {
    let t = run(&kitty_apc("a=q,f=32,s=1,v=1,i=9", &[0; 4]));
    assert!(t.kitty_images.get(9).is_none(), "query must not store");
    assert_eq!(t.pending_writes, b"\x1b_Gi=9;OK\x1b\\");
}

#[test]
fn kitty_full_reset_clears_store() {
    let mut t = run(&kitty_apc("a=t,f=32,s=1,v=1,i=1", &[1, 2, 3, 4]));
    assert!(t.kitty_images.get(1).is_some());
    let mut s = Stream::new();
    s.feed(b"\x1bc", &mut t); // RIS
    assert!(
        t.kitty_images.get(1).is_none(),
        "RIS clears the image store"
    );
}

// ── Kitty graphics placements ───────────────────────────────────────

/// A 20×24 terminal with 10×20 px cells (metrics that `a=T`/`a=p` need).
fn kitty_terminal() -> Terminal {
    let mut t = Terminal::new(GridSize::new(20, 24));
    t.set_pixel_metrics(10, 20, 200, 480);
    t
}

fn feed(t: &mut Terminal, bytes: &[u8]) {
    let mut s = Stream::new();
    s.feed(bytes, t);
}

#[test]
fn kitty_transmit_and_display_creates_placement_and_moves_cursor() {
    let mut t = kitty_terminal();
    // 25x40 px image → ceil(25/10)=3 cols, ceil(40/20)=2 rows.
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=25,v=40,i=1", &vec![0u8; 25 * 40 * 4]),
    );
    let placements = &t.primary.kitty_placements;
    assert_eq!(placements.len(), 1);
    assert_eq!((placements[0].cols, placements[0].rows), (3, 2));
    // Cursor: last row of the image (down 1), one column past the right edge (0+3).
    assert_eq!((t.primary.cursor.x, t.primary.cursor.y), (3, 1));
}

// noa-app's idle-animation timer polls `Terminal::kitty_animation_flag`
// instead of locking the terminal to call `has_kitty_animation` — this
// exercises the flag through the same VT-dispatch path the app relies on
// (`Terminal::kitty_graphics` resyncs it once per command; see
// `ImageStore::sync_animation_flag`).
#[test]
fn kitty_animation_flag_tracks_running_animation_through_vt_dispatch() {
    let mut t = kitty_terminal();
    let flag = t.kitty_animation_flag();
    assert!(!flag.load(std::sync::atomic::Ordering::Relaxed));

    // Base image only: no animation yet.
    feed(
        &mut t,
        &kitty_apc("a=t,f=32,s=2,v=1,i=1", &[10, 20, 30, 255, 40, 50, 60, 255]),
    );
    assert!(!flag.load(std::sync::atomic::Ordering::Relaxed));

    // A second frame auto-starts playback.
    feed(
        &mut t,
        &kitty_apc("a=f,i=1,f=32,s=2,v=1,X=1", &[1, 2, 3, 255, 4, 5, 6, 255]),
    );
    assert!(
        flag.load(std::sync::atomic::Ordering::Relaxed),
        "2nd frame auto-starts playback"
    );

    // `a=a,s=1` stops it explicitly.
    feed(&mut t, &kitty_apc("a=a,i=1,s=1", &[]));
    assert!(
        !flag.load(std::sync::atomic::Ordering::Relaxed),
        "explicit stop clears the flag"
    );
}

#[test]
fn kitty_placement_count_is_hard_capped() {
    let mut t = kitty_terminal();
    let placement = |id: u32| crate::KittyPlacement {
        image_id: 1,
        placement_id: id,
        anchor_abs_row: 0,
        anchor_col: 0,
        cell_x_off: 0,
        cell_y_off: 0,
        src: None,
        src_trim_y: [0.0; 2],
        cols: 1,
        rows: 1,
        req_cols: 0,
        req_rows: 0,
        cell_px: [10, 20],
        z: 0,
        is_virtual: false,
        parent: None,
    };
    let cap = crate::screen::KITTY_PLACEMENT_CAP;
    for id in 0..(cap as u32 + 8) {
        t.primary.insert_kitty_placement(placement(id));
    }
    let placements = &t.primary.kitty_placements;
    assert_eq!(placements.len(), cap);
    // Oldest placements were evicted; the newest survive.
    assert_eq!(placements[0].placement_id, 8);
    assert_eq!(placements.last().unwrap().placement_id, cap as u32 + 7);
}

#[test]
fn kitty_cursor_no_move_keeps_cursor() {
    let mut t = kitty_terminal();
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,i=1,C=1", &vec![0u8; 10 * 20 * 4]),
    );
    assert_eq!((t.primary.cursor.x, t.primary.cursor.y), (0, 0));
    assert_eq!(t.primary.kitty_placements.len(), 1);
}

#[test]
fn kitty_explicit_columns_rows_override_natural_size() {
    let mut t = kitty_terminal();
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,c=5,r=4,i=1", &vec![0u8; 10 * 20 * 4]),
    );
    let p = &t.primary.kitty_placements[0];
    assert_eq!((p.cols, p.rows), (5, 4));
}

#[test]
fn kitty_place_without_cell_metrics_is_einval() {
    let mut t = Terminal::new(GridSize::new(20, 24)); // no set_pixel_metrics
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,i=1", &vec![0u8; 10 * 20 * 4]),
    );
    assert!(t.primary.kitty_placements.is_empty());
    assert_eq!(t.pending_writes, b"\x1b_Gi=1;EINVAL:invalid request\x1b\\");
}

#[test]
fn kitty_put_displays_transmitted_image() {
    let mut t = kitty_terminal();
    feed(
        &mut t,
        &kitty_apc("a=t,f=32,s=10,v=20,i=5", &vec![0u8; 10 * 20 * 4]),
    );
    assert!(
        t.primary.kitty_placements.is_empty(),
        "a=t alone doesn't place"
    );
    feed(&mut t, b"\x1b_Ga=p,i=5\x1b\\");
    assert_eq!(t.primary.kitty_placements.len(), 1);
    assert_eq!(t.primary.kitty_placements[0].image_id, 5);
}

#[test]
fn kitty_put_missing_image_is_enoent() {
    let mut t = kitty_terminal();
    feed(&mut t, b"\x1b_Ga=p,i=99\x1b\\");
    assert_eq!(t.pending_writes, b"\x1b_Gi=99;ENOENT:file not found\x1b\\");
}

#[test]
fn kitty_unnamed_placement_overwrites() {
    let mut t = kitty_terminal();
    feed(
        &mut t,
        &kitty_apc("a=t,f=32,s=10,v=20,i=1", &vec![0u8; 10 * 20 * 4]),
    );
    feed(&mut t, b"\x1b_Ga=p,i=1\x1b\\");
    feed(&mut t, b"\x1b_Ga=p,i=1\x1b\\");
    assert_eq!(
        t.primary.kitty_placements.len(),
        1,
        "second unnamed placement overwrites the first"
    );
}

#[test]
fn kitty_delete_all_placements() {
    let mut t = kitty_terminal();
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,i=1", &vec![0u8; 10 * 20 * 4]),
    );
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,i=2", &vec![0u8; 10 * 20 * 4]),
    );
    assert_eq!(t.primary.kitty_placements.len(), 2);
    feed(&mut t, b"\x1b_Ga=d,d=a\x1b\\");
    assert!(t.primary.kitty_placements.is_empty());
    // Lowercase d=a keeps image data.
    assert!(t.kitty_images.get(1).is_some());
    assert!(t.kitty_images.get(2).is_some());
}

#[test]
fn kitty_delete_by_id_uppercase_frees_data() {
    let mut t = kitty_terminal();
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,i=1", &vec![0u8; 10 * 20 * 4]),
    );
    feed(&mut t, b"\x1b_Ga=d,d=I,i=1\x1b\\");
    assert!(t.primary.kitty_placements.is_empty());
    assert!(
        t.kitty_images.get(1).is_none(),
        "uppercase d frees the image"
    );
}

#[test]
fn kitty_delete_by_id_uppercase_frees_unplaced_image() {
    let mut t = kitty_terminal();
    feed(
        &mut t,
        &kitty_apc("a=t,f=32,s=10,v=20,i=31", &vec![0u8; 10 * 20 * 4]),
    );
    assert!(t.kitty_images.get(31).is_some());
    assert!(t.primary.kitty_placements.is_empty());
    feed(&mut t, b"\x1b_Ga=d,d=I,i=31\x1b\\");
    assert!(
        t.kitty_images.get(31).is_none(),
        "uppercase d frees an image that was never placed"
    );
}

#[test]
fn kitty_delete_by_number_uppercase_preserves_older_unplaced_image() {
    for action in ["t", "T"] {
        let mut t = kitty_terminal();
        feed(&mut t, &kitty_apc("a=t,f=32,s=1,v=1,I=9", &[1, 2, 3, 255]));
        let old_id = t.kitty_images.get_by_number(9).unwrap().id;
        feed(
            &mut t,
            &kitty_apc(&format!("a={action},f=32,s=1,v=1,I=9"), &[4, 5, 6, 255]),
        );
        let new_id = t.kitty_images.get_by_number(9).unwrap().id;
        assert_ne!(old_id, new_id);

        feed(&mut t, b"\x1b_Ga=d,d=N,I=9\x1b\\");
        assert!(t.primary.kitty_placements.is_empty());
        assert!(t.kitty_images.get(new_id).is_none());
        assert!(t.kitty_images.get(old_id).is_some());

        t.pending_writes.clear();
        feed(&mut t, format!("\x1b_Ga=p,i={old_id}\x1b\\").as_bytes());
        assert_eq!(t.pending_writes, format!("\x1b_Gi={old_id};OK\x1b\\").as_bytes());
        assert_eq!(t.primary.kitty_placements.len(), 1);
        assert_eq!(t.primary.kitty_placements[0].image_id, old_id);
    }
}

#[test]
fn kitty_delete_by_number_only_removes_newest_placements() {
    for spec in ["n", "N"] {
        let mut t = kitty_terminal();
        feed(&mut t, &kitty_apc("a=T,f=32,s=1,v=1,I=9,p=7", &[0; 4]));
        let old_id = t.kitty_images.get_by_number(9).unwrap().id;
        feed(&mut t, &kitty_apc("a=T,f=32,s=1,v=1,I=9,p=7", &[0; 4]));
        let new_id = t.kitty_images.get_by_number(9).unwrap().id;
        assert_eq!(t.primary.kitty_placements.len(), 2);

        feed(&mut t, format!("\x1b_Ga=d,d={spec},I=9,p=7\x1b\\").as_bytes());
        assert_eq!(t.primary.kitty_placements.len(), 1);
        assert_eq!(t.primary.kitty_placements[0].image_id, old_id);
        assert!(t.kitty_images.get(old_id).is_some());
        assert_eq!(t.kitty_images.get(new_id).is_some(), spec == "n");
    }
}

#[test]
fn kitty_delete_by_number_honours_placement_id() {
    let mut t = kitty_terminal();
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,I=9,p=7", &vec![0u8; 10 * 20 * 4]),
    );
    feed(&mut t, b"\x1b_Ga=p,I=9,p=8\x1b\\");
    assert_eq!(t.primary.kitty_placements.len(), 2);

    feed(&mut t, b"\x1b_Ga=d,d=n,I=9,p=7\x1b\\");
    assert_eq!(t.primary.kitty_placements.len(), 1);
    assert_eq!(t.primary.kitty_placements[0].placement_id, 8);

    // Data is still referenced by p=8, so even `d=N` keeps it ...
    feed(&mut t, b"\x1b_Ga=d,d=N,I=9,p=7\x1b\\");
    assert_eq!(t.kitty_images.ids_with_number(9).len(), 1);
    // ... until the last placement goes.
    feed(&mut t, b"\x1b_Ga=d,d=N,I=9\x1b\\");
    assert!(t.primary.kitty_placements.is_empty());
    assert!(t.kitty_images.ids_with_number(9).is_empty());
}

#[test]
fn kitty_delete_at_cursor() {
    let mut t = kitty_terminal();
    // Place at (0,0) spanning 1x1, then move cursor onto it and delete d=c.
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,i=1,C=1", &vec![0u8; 10 * 20 * 4]),
    );
    feed(&mut t, b"\x1b[1;1H"); // cursor home, over the placement
    feed(&mut t, b"\x1b_Ga=d,d=c\x1b\\");
    assert!(t.primary.kitty_placements.is_empty());
}

#[test]
fn kitty_delete_by_z() {
    let mut t = kitty_terminal();
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,i=1,z=5,C=1", &vec![0u8; 10 * 20 * 4]),
    );
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,i=2,z=9,C=1", &vec![0u8; 10 * 20 * 4]),
    );
    feed(&mut t, b"\x1b_Ga=d,d=z,z=5\x1b\\");
    assert_eq!(t.primary.kitty_placements.len(), 1);
    assert_eq!(t.primary.kitty_placements[0].image_id, 2);
}

#[test]
fn kitty_ed2_removes_intersecting_placements() {
    let mut t = kitty_terminal();
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,i=1,C=1", &vec![0u8; 10 * 20 * 4]),
    );
    feed(&mut t, b"\x1b[2J"); // ED 2
    assert!(t.primary.kitty_placements.is_empty());
}

#[test]
fn kitty_visible_placement_projects_into_viewport() {
    let mut t = kitty_terminal();
    // Place at row 5.
    feed(&mut t, b"\x1b[6;1H");
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=40,i=1,C=1", &vec![0u8; 10 * 40 * 4]),
    );
    let vis = t.kitty_visible_placements();
    assert_eq!(vis.len(), 1);
    assert_eq!(vis[0].grid_y, 5);
    assert_eq!((vis[0].cols, vis[0].rows), (1, 2));
    assert!(t.kitty_image(1).is_some());
}

#[test]
fn kitty_scroll_pushes_placement_up_via_absolute_anchor() {
    let mut t = kitty_terminal();
    feed(&mut t, b"\x1b[6;1H");
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,i=1,C=1", &vec![0u8; 10 * 20 * 4]),
    );
    assert_eq!(t.kitty_visible_placements()[0].grid_y, 5);
    // Scroll the whole screen up by 3 lines' worth of newlines from the bottom.
    feed(&mut t, b"\x1b[24;1H"); // last row
    feed(&mut t, b"\n\n\n");
    let vis = t.kitty_visible_placements();
    assert_eq!(vis.len(), 1, "placement follows content into scrollback");
    assert_eq!(vis[0].grid_y, 2, "moved up by 3 rows");
}

#[test]
fn kitty_alt_screen_placement_is_separated() {
    let mut t = kitty_terminal();
    feed(&mut t, b"\x1b[?1049h"); // enter alt screen
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,i=1,C=1", &vec![0u8; 10 * 20 * 4]),
    );
    assert_eq!(t.active().kitty_placements.len(), 1);
    feed(&mut t, b"\x1b[?1049l"); // leave alt screen
    assert!(
        t.active().kitty_placements.is_empty(),
        "alt-screen placement vanishes on return to primary"
    );
    // Image data survives (only placements are per-screen).
    assert!(t.kitty_images.get(1).is_some());
}

#[test]
fn kitty_reflow_reanchors_placement_to_same_content_row() {
    let mut t = Terminal::new(GridSize::new(20, 4));
    t.set_pixel_metrics(10, 20, 200, 80);
    // A 30-char logical line at the top wraps into two rows at 20 cols.
    feed(&mut t, b"\x1b[H");
    feed(&mut t, &[b'A'; 30]);
    feed(&mut t, b"\r\nIMGROW\r");
    // Place a 1×1 image over the IMGROW row (C=1 keeps the cursor put).
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,i=1,C=1", &vec![0u8; 10 * 20 * 4]),
    );
    // Scroll once from the bottom so the wrapped line moves into scrollback.
    feed(&mut t, b"\x1b[4;1H\r\nTAIL\n");

    let find_imgrow = |t: &Terminal| -> i32 {
        (0..t.primary.rows as usize)
            .find(|&y| row_text(t, y, 6) == "IMGROW")
            .map(|y| y as i32)
            .expect("IMGROW still on screen")
    };
    let before = t.kitty_visible_placements();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].grid_y, find_imgrow(&t), "anchored on IMGROW row");

    // Widen so the 30-char line un-wraps to one row: the scrollback shrinks by a
    // row and every row below shifts up. The placement must track IMGROW.
    t.resize(GridSize::new(40, 4));

    let after = t.kitty_visible_placements();
    assert_eq!(after.len(), 1, "placement survives the reflow");
    assert_eq!(
        after[0].grid_y,
        find_imgrow(&t),
        "placement follows IMGROW to its new row"
    );
}

#[test]
fn kitty_reflow_drops_placement_whose_anchor_is_discarded() {
    let mut t = Terminal::new(GridSize::new(20, 4));
    t.set_pixel_metrics(10, 20, 200, 80);
    // Six short lines: L0/L1 spill into scrollback, L2..L5 fill the grid.
    for i in 0..6 {
        feed(&mut t, format!("L{i}\r\n").as_bytes());
    }
    // Place a 1×1 image on the last content row, then move the cursor to the top.
    feed(&mut t, b"\x1b[4;1H");
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,i=1,C=1", &vec![0u8; 10 * 20 * 4]),
    );
    feed(&mut t, b"\x1b[1;1H");
    assert_eq!(t.primary.kitty_placements.len(), 1);

    // Reflow with the cursor near the top drops the rows below the grid window,
    // including the placement's anchor line — the content is gone, so is it.
    t.resize(GridSize::new(40, 4));
    assert!(
        t.primary.kitty_placements.is_empty(),
        "a placement whose anchor content the reflow discards is removed"
    );
}

#[test]
fn kitty_placement_pruned_when_its_row_is_evicted() {
    let mut t = Terminal::new(GridSize::new(20, 4));
    t.set_pixel_metrics(10, 20, 200, 80);
    t.set_scrollback_limit_bytes(1); // keep essentially no history
    // Place a 1×1 image at the top, then scroll far past it. Eviction is
    // page-granular, so it takes more than a page of full-width rows to strand
    // the anchor.
    feed(&mut t, b"\x1b[1;1H");
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,i=1,C=1", &vec![0u8; 10 * 20 * 4]),
    );
    assert_eq!(t.primary.kitty_placements.len(), 1);
    let mut s = Stream::new();
    feed_full_rows(&mut s, &mut t, 20, 1000);

    assert!(t.primary.rows_evicted() > 1, "the anchor row scrolled off");
    assert!(
        t.primary.kitty_placements.is_empty(),
        "eviction prunes the stranded placement"
    );
    // The image data lingers but nothing references it now, so a quota sweep is
    // free to reclaim it (it no longer appears in the referenced-id set).
    assert!(t.kitty_images.get(1).is_some());
}

// ── SIXEL graphics (DCS → raster → image store → placement) ─────────

fn sixel_dcs(body: &[u8]) -> Vec<u8> {
    let mut out = b"\x1bP".to_vec();
    out.extend_from_slice(body);
    out.extend_from_slice(b"\x1b\\");
    out
}

#[test]
fn sixel_dcs_rasterizes_and_places_image() {
    let mut t = kitty_terminal();

    feed(&mut t, &sixel_dcs(b"q#1;2;100;0;0@A"));

    assert_eq!(t.primary.kitty_placements.len(), 1);
    let placement = &t.primary.kitty_placements[0];
    let image = t.kitty_image(placement.image_id).unwrap();
    assert_eq!((image.width, image.height), (2, 6));
    assert_eq!(&image.rgba[0..4], &[255, 0, 0, 255]);
    let second_col_row_1 = ((image.width as usize) + 1) * 4;
    assert_eq!(
        &image.rgba[second_col_row_1..second_col_row_1 + 4],
        &[255, 0, 0, 255]
    );
    assert_eq!((placement.cols, placement.rows), (1, 1));
    assert_eq!((t.primary.cursor.x, t.primary.cursor.y), (1, 0));
}

#[test]
fn sixel_repeat_and_raster_attributes_determine_size() {
    let mut t = kitty_terminal();

    feed(&mut t, &sixel_dcs(br#"q"1;1;12;7#2;2;0;100;0!3@-?"#));

    let placement = &t.primary.kitty_placements[0];
    let image = t.kitty_image(placement.image_id).unwrap();
    assert_eq!((image.width, image.height), (12, 12));
    assert_eq!((placement.cols, placement.rows), (2, 1));
    for x in 0..3 {
        let i = x * 4;
        assert_eq!(&image.rgba[i..i + 4], &[0, 255, 0, 255]);
    }
}

#[test]
fn sixel_without_pixel_metrics_is_ignored() {
    let mut t = Terminal::new(GridSize::new(20, 24));

    feed(&mut t, &sixel_dcs(b"q#1;2;100;0;0@"));

    assert!(t.primary.kitty_placements.is_empty());
    assert_eq!(t.kitty_images.len(), 0);
}

// ── Kitty Unicode placeholders (U+10EEEE) ───────────────────────────

/// Row/column/most-significant-byte diacritics for values 0, 1, 2 (the first
/// three entries of Kitty's table).
const DIA: [char; 3] = ['\u{0305}', '\u{030D}', '\u{030E}'];

/// Write a placeholder cell (`U+10EEEE`) at grid `(x, y)`, encoding image id in
/// the fg, placement id in the underline color, and the given diacritics.
fn put_placeholder(t: &mut Terminal, x: usize, y: usize, id: u32, diacritics: &[char]) {
    let cell = &mut t.primary.grid[y].cells[x];
    cell.ch = crate::PLACEHOLDER;
    cell.fg = Color::Rgb(Rgb::new(
        ((id >> 16) & 0xff) as u8,
        ((id >> 8) & 0xff) as u8,
        (id & 0xff) as u8,
    ));
    cell.clear_combining();
    for &d in diacritics {
        cell.push_combining(d);
    }
}

/// A 20×24 terminal holding image id 1 (30×40 px) placed as a virtual 3×2 cell
/// grid, so each virtual cell maps to a clean 10×20 px image tile.
fn kitty_virtual_terminal() -> Terminal {
    let mut t = kitty_terminal();
    feed(
        &mut t,
        &kitty_apc(
            "a=T,f=32,s=30,v=40,i=1,U=1,c=3,r=2,C=1",
            &vec![0u8; 30 * 40 * 4],
        ),
    );
    // The virtual placement is stored but excluded from direct rendering.
    assert_eq!(t.primary.kitty_placements.len(), 1);
    assert!(t.primary.kitty_placements[0].is_virtual);
    assert!(t.kitty_visible_placements().is_empty());
    t
}

#[test]
fn a_picture_is_stored_from_its_transfer_until_it_is_deleted_wherever_it_is() {
    let sent = kitty_apc("a=t,f=32,s=1,v=1,i=1,q=2", &[0; 4]);
    let shown = kitty_apc("a=T,f=32,s=1,v=1,i=1,q=2", &[0; 4]);
    let pushed_into_the_history = [&shown[..], &b"\r\n".repeat(60)].concat();
    let under_the_other_screen = [&shown[..], b"\x1b[?1049h"].concat();
    let on_the_hidden_screen = [b"\x1b[?47h", &shown[..], b"\x1b[?47l"].concat();
    for (output, back_to_its_screen) in [
        (&sent, &b""[..]),
        (&shown, b""),
        (&pushed_into_the_history, b""),
        (&under_the_other_screen, b"\x1b[?1049l"),
        (&on_the_hidden_screen, b"\x1b[?47h"),
    ] {
        let deleted = [back_to_its_screen, b"\x1b_Ga=d,d=I,i=1\x1b\\"].concat();
        for end in [&b"\x1bc"[..], &deleted] {
            let mut t = kitty_terminal();
            assert!(!t.stores_a_picture());
            feed(&mut t, output);
            assert!(t.stores_a_picture());
            feed(&mut t, end);
            assert!(!t.stores_a_picture());
        }
    }
}

#[test]
fn an_unfinished_picture_grows_with_each_of_its_chunks() {
    let mut t = kitty_terminal();
    assert_eq!(t.bytes_of_an_unfinished_picture(), None);
    feed(&mut t, &kitty_apc("a=t,f=32,s=1,v=3,i=1,m=1", &[0; 4]));
    assert_eq!(t.bytes_of_an_unfinished_picture(), Some(4));
    feed(&mut t, &kitty_apc("m=1", &[0; 4]));
    assert_eq!(t.bytes_of_an_unfinished_picture(), Some(8));
    feed(&mut t, &kitty_apc("m=0", &[0; 4]));
    assert_eq!(t.bytes_of_an_unfinished_picture(), None);
    assert!(t.stores_a_picture());
}

#[test]
fn placeholder_run_resolves_source_tile() {
    let mut t = kitty_virtual_terminal();
    // Row 0 of the image across all three columns: first cell fully specified,
    // the next two infer column +1.
    put_placeholder(&mut t, 0, 0, 1, &[DIA[0], DIA[0]]);
    put_placeholder(&mut t, 1, 0, 1, &[]);
    put_placeholder(&mut t, 2, 0, 1, &[]);

    let placements = t.kitty_placeholder_placements();
    assert_eq!(placements.len(), 1, "three cells fuse into one run");
    let p = &placements[0];
    assert_eq!((p.grid_x, p.grid_y), (0, 0));
    assert_eq!((p.cols, p.rows), (3, 1));
    assert_eq!(p.image_id, 1);
    // Whole first image row: x=0, y=0, w=30 (3×10), h=20 (40/2).
    assert_eq!(p.src, Some([0, 0, 30, 20]));
    assert_eq!(p.z, 0);
}

#[test]
fn placeholder_second_row_offsets_source_y() {
    let mut t = kitty_virtual_terminal();
    // Image row 1, single column 0 → lower tile of the image.
    put_placeholder(&mut t, 4, 2, 1, &[DIA[1], DIA[0]]);
    let placements = t.kitty_placeholder_placements();
    assert_eq!(placements.len(), 1);
    let p = &placements[0];
    assert_eq!((p.grid_x, p.grid_y), (4, 2));
    assert_eq!((p.cols, p.rows), (1, 1));
    assert_eq!(p.src, Some([0, 20, 10, 20]), "image row 1 starts at y=20");
}

#[test]
fn placeholder_without_virtual_placement_draws_nothing() {
    let mut t = kitty_terminal();
    // A placeholder referencing image 7, which has no virtual placement.
    put_placeholder(&mut t, 0, 0, 7, &[DIA[0], DIA[0]]);
    assert!(
        t.kitty_placeholder_placements().is_empty(),
        "no virtual placement ⇒ nothing to resolve"
    );
}

#[test]
fn placeholder_id_mismatch_is_skipped() {
    let mut t = kitty_virtual_terminal();
    // Virtual placement is for image 1; a placeholder for image 2 resolves to
    // nothing even though a virtual placement exists.
    put_placeholder(&mut t, 0, 0, 2, &[DIA[0], DIA[0]]);
    assert!(t.kitty_placeholder_placements().is_empty());
}

#[test]
fn placeholder_column_jump_splits_run() {
    let mut t = kitty_virtual_terminal();
    // Column 0 then an explicit jump to column 2 (skipping 1) ⇒ two runs.
    put_placeholder(&mut t, 0, 0, 1, &[DIA[0], DIA[0]]);
    put_placeholder(&mut t, 1, 0, 1, &[DIA[0], DIA[2]]);
    let placements = t.kitty_placeholder_placements();
    assert_eq!(
        placements.len(),
        2,
        "non-contiguous image columns don't fuse"
    );
    assert_eq!(placements[0].src, Some([0, 0, 10, 20]));
    assert_eq!(placements[1].src, Some([20, 0, 10, 20]), "column 2 tile");
}

#[test]
fn kitty_rectangle_scroll_moves_only_placements_inside_the_margins() {
    let mut t = kitty_terminal();
    // One image left of the margins (col 1) and one inside them (col 8).
    feed(&mut t, b"\x1b[6;1H");
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,i=1,C=1", &vec![0u8; 10 * 20 * 4]),
    );
    feed(&mut t, b"\x1b[6;8H");
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,i=2,C=1", &vec![0u8; 10 * 20 * 4]),
    );
    // DECSLRM 5..15 + DECSTBM 2..12, then LF at the region bottom scrolls only
    // the rectangle; columns outside the margins are untouched.
    feed(&mut t, b"\x1b[?69h\x1b[5;15s\x1b[2;12r\x1b[12;5H\n");
    assert_eq!(placement_at(&t, 1, 0), (0, 5), "outside the margins: untouched");
    assert_eq!(placement_at(&t, 2, 0), (7, 4), "inside: moves with the text");
}

// N06: the app's "Clear Scrollback" (`Terminal::clear_scrollback`, not
// `ED 3`) must collapse placement anchors with the history it removes, or a
// live-area image jumps `scrollback_len` rows down and off-screen.
#[test]
fn kitty_clear_scrollback_reanchors_live_placements_and_drops_history_ones() {
    let mut t = kitty_terminal();
    // One image on the first row, then push it into history with a screenful
    // of newlines plus a few more so the scrollback is non-empty.
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,i=1,C=1", &vec![0u8; 10 * 20 * 4]),
    );
    feed(&mut t, b"\x1b[24;1H");
    feed(&mut t, &[b'\n'; 30]);
    assert!(
        t.scrollback_len() >= 30,
        "the first image is in history now"
    );
    // A second image on live row 2.
    feed(&mut t, b"\x1b[3;1H");
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=10,v=20,i=2,C=1", &vec![0u8; 10 * 20 * 4]),
    );
    let before = t.kitty_visible_placements();
    assert_eq!(before.len(), 1);
    assert_eq!((before[0].image_id, before[0].grid_y), (2, 2));

    t.clear_scrollback();

    assert_eq!(t.scrollback_len(), 0);
    assert_eq!(
        t.primary.kitty_placements.len(),
        1,
        "the history-anchored image is gone with the history"
    );
    let after = t.kitty_visible_placements();
    assert_eq!(after.len(), 1, "the live image is still visible");
    assert_eq!(
        (after[0].image_id, after[0].grid_y),
        (2, 2),
        "the live image keeps its screen row"
    );
}

// ── Relative placements (`P=`/`Q=`/`H=`/`V=`) ───────────────────────

/// Send a data-less Kitty graphics command (`a=p`, `a=d`, ...).
fn kitty_cmd(t: &mut Terminal, ctrl: &str) {
    feed(t, format!("\x1b_G{ctrl}\x1b\\").as_bytes());
}

/// A 20×24 terminal (10×20 px cells) holding one-cell images 1 and 2, with
/// image 1 placed as `p=1` at grid (2, 3) without moving the cursor.
fn kitty_parent_terminal() -> Terminal {
    let mut t = kitty_terminal();
    for id in [1, 2] {
        feed(
            &mut t,
            &kitty_apc(&format!("a=t,f=32,s=10,v=20,i={id},q=2"), &[0u8; 10 * 20 * 4]),
        );
    }
    feed(&mut t, b"\x1b[4;3H");
    kitty_cmd(&mut t, "a=p,i=1,p=1,C=1,q=2");
    t
}

fn placement_at(t: &Terminal, image_id: u32, placement_id: u32) -> (i32, i32) {
    let p = t
        .kitty_visible_placements()
        .into_iter()
        .chain(t.kitty_placeholder_placements())
        .find(|p| (p.image_id, p.placement_id) == (image_id, placement_id))
        .expect("placement is visible");
    (p.grid_x, p.grid_y)
}

#[test]
fn relative_placement_is_offset_from_parent_and_keeps_cursor() {
    let mut t = kitty_parent_terminal();
    feed(&mut t, b"\x1b[10;10H");
    kitty_cmd(&mut t, "a=p,i=2,p=5,P=1,Q=1,H=3,V=2");
    assert_eq!(t.pending_writes, b"\x1b_Gi=2,p=5;OK\x1b\\");
    assert_eq!(placement_at(&t, 2, 5), (5, 5), "parent (2,3) + (3,2)");
    assert_eq!(
        (t.primary.cursor.x, t.primary.cursor.y),
        (9, 9),
        "relative placements never move the cursor, even without C=1"
    );
}

#[test]
fn relative_placement_negative_offset_may_leave_the_grid() {
    let mut t = kitty_parent_terminal();
    kitty_cmd(&mut t, "a=p,i=2,p=5,P=1,Q=1,H=-4,V=-1,q=2");
    assert_eq!(placement_at(&t, 2, 5), (-2, 2));
}

#[test]
fn relative_placement_follows_parent_when_parent_moves() {
    let mut t = kitty_parent_terminal();
    kitty_cmd(&mut t, "a=p,i=2,p=5,P=1,Q=1,H=1,q=2");
    // Re-putting p=1 elsewhere replaces (moves) the parent.
    feed(&mut t, b"\x1b[8;6H");
    kitty_cmd(&mut t, "a=p,i=1,p=1,C=1,q=2");
    assert_eq!(placement_at(&t, 2, 5), (6, 7));
    // The child's stored anchor tracks it too, so cell deletes find it there.
    kitty_cmd(&mut t, "a=d,d=p,x=7,y=8");
    assert!(t.primary.kitty_placement((2, 5)).is_none());
}

#[test]
fn relative_placement_chain_offsets_accumulate() {
    let mut t = kitty_parent_terminal();
    kitty_cmd(&mut t, "a=p,i=2,p=5,P=1,Q=1,H=1,V=1,q=2");
    kitty_cmd(&mut t, "a=p,i=2,p=6,P=2,Q=5,H=1,V=1,q=2");
    assert_eq!(placement_at(&t, 2, 6), (4, 5));
}

#[test]
fn relative_placement_missing_parent_is_enoparent() {
    let mut t = kitty_parent_terminal();
    kitty_cmd(&mut t, "a=p,i=2,p=5,P=1,Q=9");
    assert_eq!(
        t.pending_writes,
        b"\x1b_Gi=2,p=5;ENOPARENT:parent placement not found\x1b\\"
    );
    assert!(t.primary.kitty_placement((2, 5)).is_none());
}

#[test]
fn relative_placement_cycle_is_ecycle() {
    let mut t = kitty_parent_terminal();
    kitty_cmd(&mut t, "a=p,i=2,p=5,P=1,Q=1,q=2");
    // Re-putting the root relative to its own child would close a loop.
    kitty_cmd(&mut t, "a=p,i=1,p=1,P=2,Q=5");
    assert_eq!(
        t.pending_writes,
        b"\x1b_Gi=1,p=1;ECYCLE:relative placement cycle\x1b\\"
    );
    // A placement cannot be its own parent either.
    t.pending_writes.clear();
    kitty_cmd(&mut t, "a=p,i=1,p=1,P=1,Q=1");
    assert_eq!(
        t.pending_writes,
        b"\x1b_Gi=1,p=1;ECYCLE:relative placement cycle\x1b\\"
    );
    assert_eq!(placement_at(&t, 1, 1), (2, 3), "rejected re-put keeps the root");
}

#[test]
fn relative_placement_chain_depth_is_capped() {
    let mut t = kitty_parent_terminal();
    let max = crate::screen::KITTY_MAX_RELATIVE_DEPTH as u32;
    // Chain links 1..=max are accepted: p=10+n is relative to its predecessor.
    let mut parent = (1, 1);
    for n in 1..=max {
        kitty_cmd(
            &mut t,
            &format!("a=p,i=2,p={},P={},Q={},H=1,q=1", 10 + n, parent.0, parent.1),
        );
        parent = (2, 10 + n);
    }
    assert!(t.pending_writes.is_empty(), "every link within the cap is OK");
    kitty_cmd(
        &mut t,
        &format!("a=p,i=2,p=99,P={},Q={}", parent.0, parent.1),
    );
    assert_eq!(
        t.pending_writes,
        b"\x1b_Gi=2,p=99;ETOODEEP:relative placement chain too deep\x1b\\"
    );
}

#[test]
fn relative_virtual_placement_is_invalid() {
    let mut t = kitty_parent_terminal();
    kitty_cmd(&mut t, "a=p,i=2,p=5,U=1,P=1,Q=1");
    assert_eq!(t.pending_writes, b"\x1b_Gi=2,p=5;EINVAL:invalid request\x1b\\");
}

#[test]
fn deleting_parent_deletes_children_but_lowercase_keeps_their_images() {
    let mut t = kitty_parent_terminal();
    kitty_cmd(&mut t, "a=p,i=2,p=5,P=1,Q=1,q=2");
    kitty_cmd(&mut t, "a=p,i=2,p=6,P=2,Q=5,q=2");
    kitty_cmd(&mut t, "a=d,d=i,i=1,p=1");
    assert!(t.primary.kitty_placements.is_empty());
    assert!(t.kitty_images.get(1).is_some());
    assert!(t.kitty_images.get(2).is_some(), "as Ghostty: only d=I frees");
}

#[test]
fn uppercase_delete_of_parent_frees_its_childrens_orphaned_images() {
    let mut t = kitty_parent_terminal();
    kitty_cmd(&mut t, "a=p,i=2,p=5,P=1,Q=1,q=2");
    kitty_cmd(&mut t, "a=p,i=2,p=6,P=2,Q=5,q=2");
    kitty_cmd(&mut t, "a=d,d=I,i=1,p=1");
    assert!(t.primary.kitty_placements.is_empty());
    assert!(t.kitty_images.get(1).is_none());
    assert!(t.kitty_images.get(2).is_none(), "child image had no placements left");
}

#[test]
fn cascaded_child_image_survives_while_still_placed_elsewhere() {
    let mut t = kitty_parent_terminal();
    kitty_cmd(&mut t, "a=p,i=2,p=5,P=1,Q=1,q=2");
    kitty_cmd(&mut t, "a=p,i=2,p=7,C=1,q=2");
    kitty_cmd(&mut t, "a=d,d=I,i=1,p=1");
    assert!(t.primary.kitty_placement((2, 5)).is_none());
    assert!(t.primary.kitty_placement((2, 7)).is_some());
    assert!(t.kitty_images.get(2).is_some());
}

#[test]
fn parent_scrolled_out_of_region_takes_children_with_it() {
    let mut t = kitty_parent_terminal();
    // Child sits outside the scroll region; parent (row 3) is inside it.
    kitty_cmd(&mut t, "a=p,i=2,p=5,P=1,Q=1,V=10,q=2");
    feed(&mut t, b"\x1b[2;6r\x1b[6;1H\n\n\n");
    assert!(t.primary.kitty_placement((1, 1)).is_none());
    assert!(
        t.primary.kitty_placement((2, 5)).is_none(),
        "orphaned child is deleted, not left dangling"
    );
}

#[test]
fn parent_scrolled_out_of_region_keeps_its_childs_image() {
    let mut t = kitty_parent_terminal();
    kitty_cmd(&mut t, "a=p,i=2,p=5,P=1,Q=1,V=10,q=2");
    feed(&mut t, b"\x1b[2;6r\x1b[6;1H\n\n\n");
    assert!(t.primary.kitty_placement((2, 5)).is_none());
    // Ghostty frees orphaned children's images only for `a=d`; automatic
    // removals keep the data.
    assert!(t.kitty_images.get(2).is_some());
}

#[test]
fn relative_placement_of_virtual_parent_uses_placeholder_origin() {
    let mut t = kitty_virtual_terminal();
    feed(
        &mut t,
        &kitty_apc("a=t,f=32,s=10,v=20,i=2,q=2", &[0u8; 10 * 20 * 4]),
    );
    // The virtual placement (image 1, p=0) is drawn by placeholders whose
    // top-left cell is (4, 2).
    put_placeholder(&mut t, 4, 2, 1, &[DIA[0], DIA[0]]);
    put_placeholder(&mut t, 5, 2, 1, &[]);
    put_placeholder(&mut t, 4, 3, 1, &[DIA[1], DIA[0]]);
    kitty_cmd(&mut t, "a=p,i=2,p=5,P=1,Q=0,H=1,V=-1,q=2");
    assert!(
        t.kitty_visible_placements().is_empty(),
        "virtual-rooted chains are positioned by the placeholder pass"
    );
    assert_eq!(placement_at(&t, 2, 5), (5, 1));
}

#[test]
fn relative_placement_below_the_grid_survives_reflow_with_its_parent() {
    let mut t = kitty_parent_terminal();
    // Parent on row 3; child 22 rows lower, past the 24-row grid.
    kitty_cmd(&mut t, "a=p,i=2,p=5,P=1,Q=1,V=22,q=2");
    // Width change → reflow; growing to 30 rows brings row 25 on screen.
    t.resize(GridSize::new(30, 30));
    assert_eq!(placement_at(&t, 1, 1), (2, 3));
    assert_eq!(placement_at(&t, 2, 5), (2, 25), "child follows the reflowed parent");
}

#[test]
fn cell_delete_hits_child_of_virtual_parent_where_it_is_drawn() {
    let mut t = kitty_virtual_terminal();
    feed(
        &mut t,
        &kitty_apc("a=t,f=32,s=10,v=20,i=2,q=2", &[0u8; 10 * 20 * 4]),
    );
    put_placeholder(&mut t, 4, 2, 1, &[DIA[0], DIA[0]]);
    kitty_cmd(&mut t, "a=p,i=2,p=5,P=1,Q=0,H=1,V=-1,q=2");
    assert_eq!(placement_at(&t, 2, 5), (5, 1));
    kitty_cmd(&mut t, "a=d,d=p,x=6,y=2");
    assert!(t.primary.kitty_placement((2, 5)).is_none());
}

#[test]
fn child_of_virtual_parent_is_hidden_once_its_placeholders_leave_the_viewport() {
    let mut t = kitty_virtual_terminal();
    feed(
        &mut t,
        &kitty_apc("a=t,f=32,s=10,v=20,i=2,q=2", &[0u8; 10 * 20 * 4]),
    );
    // Placeholder block (image rows 0–1) at the top-left; child 3 rows down.
    put_placeholder(&mut t, 0, 0, 1, &[DIA[0], DIA[0]]);
    put_placeholder(&mut t, 0, 1, 1, &[DIA[1], DIA[0]]);
    kitty_cmd(&mut t, "a=p,i=2,p=5,P=1,Q=0,H=4,V=3,q=2");
    // Scroll two lines: the whole placeholder block moves into scrollback.
    feed(&mut t, b"\x1b[24;1H\n\n");
    assert!(
        t.kitty_placeholder_placements()
            .iter()
            .all(|p| p.image_id != 1),
        "parent's placeholders are off-screen"
    );
    // As Ghostty: the root is positioned from the rows it renders, so with
    // no placeholder there the child is not drawn even though it would fit.
    assert!(
        t.kitty_placeholder_placements()
            .iter()
            .all(|p| p.image_id != 2)
    );
}

#[test]
fn virtual_parent_origin_comes_from_its_placeholders_in_the_viewport() {
    let mut t = kitty_virtual_terminal();
    feed(
        &mut t,
        &kitty_apc("a=t,f=32,s=10,v=20,i=2,q=2", &[0u8; 10 * 20 * 4]),
    );
    // Two placeholder copies of the same virtual placement: rows 0 and 20.
    put_placeholder(&mut t, 0, 0, 1, &[DIA[0], DIA[0]]);
    put_placeholder(&mut t, 3, 20, 1, &[DIA[0], DIA[0]]);
    kitty_cmd(&mut t, "a=p,i=2,p=5,P=1,Q=0,q=2");
    assert_eq!(placement_at(&t, 2, 5), (0, 0));
    // Ten lines up, only the row-20 copy (now row 10) is in the viewport.
    feed(&mut t, b"\x1b[24;1H\n\n\n\n\n\n\n\n\n\n");
    assert_eq!(placement_at(&t, 2, 5), (3, 10));
}

#[test]
fn cell_delete_ignores_child_drawn_left_of_the_grid() {
    let mut t = kitty_parent_terminal();
    // Drawn at (-2, 2): it covers no on-grid cell.
    kitty_cmd(&mut t, "a=p,i=2,p=5,P=1,Q=1,H=-4,V=-1,q=2");
    kitty_cmd(&mut t, "a=d,d=p,x=1,y=3");
    kitty_cmd(&mut t, "a=d,d=x,x=1");
    assert!(
        t.primary.kitty_placement((2, 5)).is_some(),
        "negative positions are not clamped onto column 0"
    );
}

#[test]
fn positional_removals_ignore_a_relative_placements_own_anchor() {
    let mut t = kitty_parent_terminal();
    // Created with the cursor on row 10, but drawn beside the parent (row 3).
    feed(&mut t, b"\x1b[11;1H");
    kitty_cmd(&mut t, "a=p,i=2,p=5,P=1,Q=1,H=1,q=2");
    // Scroll a region covering row 10 but not the parent.
    feed(&mut t, b"\x1b[9;13r\x1b[13;1H\n");
    assert_eq!(placement_at(&t, 2, 5), (3, 3), "child lives with its parent");
}

// ── Ghostty 1.4.0 delete / transmit parity ─────────────────────────────

/// `kitty_terminal` with one-cell image `id` transmitted (not placed).
fn transmit_cell_image(t: &mut Terminal, id: u32, extra: &str) {
    feed(
        t,
        &kitty_apc(&format!("a=t,f=32,s=10,v=20,i={id},q=2{extra}"), &[0u8; 10 * 20 * 4]),
    );
}

#[test]
fn delete_all_spares_placements_in_scrollback_and_virtual_ones() {
    let mut t = kitty_terminal();
    for id in [1, 2, 3] {
        transmit_cell_image(&mut t, id, "");
    }
    kitty_cmd(&mut t, "a=p,i=1,q=2");
    feed(&mut t, &b"\n".repeat(30)); // image 1 scrolls into scrollback
    kitty_cmd(&mut t, "a=p,i=2,q=2");
    kitty_cmd(&mut t, "a=p,i=3,U=1,c=1,r=1,q=2");
    kitty_cmd(&mut t, "a=d,d=A");
    let left: Vec<u32> = t.primary.kitty_placements.iter().map(|p| p.image_id).collect();
    assert_eq!(left, [1, 3]);
    assert!(t.kitty_images.get(2).is_none());
}

#[test]
fn delete_all_keeps_unrelated_unplaced_images() {
    let mut t = kitty_terminal();
    transmit_cell_image(&mut t, 1, "");
    kitty_cmd(&mut t, "a=d,d=A");
    assert!(t.kitty_images.get(1).is_some());
}

#[test]
fn uppercase_delete_of_a_missing_placement_keeps_the_image() {
    let mut t = kitty_terminal();
    // `I=` alone: auto id 1 (with `i=` too it would be rejected).
    feed(&mut t, &kitty_apc("a=t,f=32,s=10,v=20,I=5,q=2", &[0u8; 10 * 20 * 4]));
    kitty_cmd(&mut t, "a=d,d=I,i=1,p=9");
    kitty_cmd(&mut t, "a=d,d=N,I=5,p=9");
    assert!(t.kitty_images.get(1).is_some());
    kitty_cmd(&mut t, "a=d,d=I,i=1");
    assert!(t.kitty_images.get(1).is_none(), "without p= the image is freed");
}

#[test]
fn range_delete_frees_unplaced_images_and_accepts_empty_ranges() {
    let mut t = kitty_terminal();
    for id in [1, 2, 3] {
        transmit_cell_image(&mut t, id, "");
    }
    kitty_cmd(&mut t, "a=d,d=R,x=3,y=2");
    assert_eq!(t.kitty_images.len(), 3, "x > y is an empty range");
    kitty_cmd(&mut t, "a=d,d=R,y=2");
    assert!(t.kitty_images.get(1).is_none() && t.kitty_images.get(2).is_none());
    assert!(t.kitty_images.get(3).is_some());
}

#[test]
fn erase_display_reclaims_unplaced_images_but_not_scrollback_ones() {
    let mut t = kitty_terminal();
    for id in [1, 2, 3] {
        transmit_cell_image(&mut t, id, "");
    }
    kitty_cmd(&mut t, "a=p,i=1,q=2");
    feed(&mut t, &b"\n".repeat(30));
    kitty_cmd(&mut t, "a=p,i=2,q=2");
    feed(&mut t, b"\x1b[2J");
    assert!(t.kitty_images.get(1).is_some(), "placed in scrollback");
    assert!(t.kitty_images.get(2).is_none(), "its on-screen placement was erased");
    assert!(t.kitty_images.get(3).is_none(), "never placed");
}

#[test]
fn retransmitting_an_id_drops_its_placements_as_the_transfer_begins() {
    let mut t = kitty_terminal();
    transmit_cell_image(&mut t, 1, "");
    kitty_cmd(&mut t, "a=p,i=1,q=2");
    // First chunk of a replacement: the old image is gone at once.
    kitty_cmd(&mut t, "a=t,f=32,s=10,v=20,i=1,m=1,q=2;AAAA");
    assert!(t.primary.kitty_placements.is_empty());
    assert!(t.kitty_images.get(1).is_none());
    // Interrupted by another command: nothing stale comes back.
    kitty_cmd(&mut t, "a=p,i=1,q=1");
    assert!(t.primary.kitty_placements.is_empty());
}

#[test]
fn query_with_an_existing_id_keeps_the_image() {
    let mut t = kitty_terminal();
    transmit_cell_image(&mut t, 1, "");
    kitty_cmd(&mut t, "a=p,i=1,q=2");
    feed(
        &mut t,
        &kitty_apc("a=q,f=32,s=10,v=20,i=1,q=2", &[0u8; 10 * 20 * 4]),
    );
    assert_eq!(t.primary.kitty_placements.len(), 1);
    assert!(t.kitty_images.get(1).is_some());
}

#[test]
fn quota_evicts_transient_images_first() {
    let mut t = kitty_terminal();
    // Room for exactly two one-cell images.
    t.set_kitty_image_limit(2 * 10 * 20 * 4);
    transmit_cell_image(&mut t, 1, "");
    transmit_cell_image(&mut t, 2, ",N=1");
    transmit_cell_image(&mut t, 3, "");
    assert!(t.kitty_images.get(2).is_none(), "the newer but transient image goes first");
    assert!(t.kitty_images.get(1).is_some() && t.kitty_images.get(3).is_some());
}

#[test]
fn quota_evicts_placed_transient_images_after_unplaced_ones() {
    let mut t = kitty_terminal();
    t.set_kitty_image_limit(10 * 20 * 4);
    transmit_cell_image(&mut t, 1, ",N=1");
    kitty_cmd(&mut t, "a=p,i=1,q=2");
    transmit_cell_image(&mut t, 2, "");
    assert!(t.kitty_images.get(1).is_some(), "placed images outrank the hint");
    assert!(t.kitty_images.get(2).is_none());
}

// ── Region scrolls move images (Ghostty 1.4.0 `scroll margins` tests) ──

/// Place a 10×(20·`rows`) px image `id` (one cell wide, `rows` tall) at grid
/// row `row`, column 0, without moving the cursor. Extra keys go in `extra`.
fn place_tall(t: &mut Terminal, id: u32, rows: u32, row: u16, extra: &str) {
    let h = 20 * rows;
    feed(t, &kitty_apc(&format!("a=t,f=32,s=10,v={h},i={id},q=2"), &vec![0u8; (10 * h * 4) as usize]));
    feed(t, format!("\x1b[{};1H", row + 1).as_bytes());
    kitty_cmd(t, &format!("a=p,i={id},C=1,q=2{extra}"));
}

/// `(grid_y, rows, src)` of image `id`'s placement, if it still exists.
fn tall_state(t: &Terminal, id: u32) -> Option<(i32, u16, Option<[u32; 4]>)> {
    t.kitty_visible_placements()
        .into_iter()
        .find(|p| p.image_id == id)
        .map(|p| (p.grid_y, p.rows, p.src))
}

#[test]
fn region_scroll_moves_an_inside_image_and_clips_it_at_the_top() {
    let mut t = kitty_terminal();
    place_tall(&mut t, 1, 2, 2, "");
    feed(&mut t, b"\x1b[2;5r\x1b[5;1H\n");
    assert_eq!(tall_state(&t, 1), Some((1, 2, Some([0, 0, 10, 40]))));
    feed(&mut t, b"\n");
    assert_eq!(tall_state(&t, 1), Some((1, 1, Some([0, 20, 10, 20]))));
    feed(&mut t, b"\n");
    assert_eq!(tall_state(&t, 1), None, "clipped away entirely");
    assert!(t.kitty_images.get(1).is_some(), "the image is retained");
}

#[test]
fn reverse_index_clips_an_inside_image_at_the_bottom() {
    let mut t = kitty_terminal();
    place_tall(&mut t, 1, 2, 3, "");
    feed(&mut t, b"\x1b[2;5r\x1b[2;1H\x1bM");
    assert_eq!(tall_state(&t, 1), Some((4, 1, Some([0, 0, 10, 20]))));
    feed(&mut t, b"\x1bM");
    assert_eq!(tall_state(&t, 1), None);
}

#[test]
fn region_scroll_clips_a_scaled_image_proportionally() {
    let mut t = kitty_terminal();
    // 10×80 px squeezed into 2 rows: each row shows 40 source px.
    feed(&mut t, &kitty_apc("a=t,f=32,s=10,v=80,i=1,q=2", &vec![0u8; 10 * 80 * 4]));
    feed(&mut t, b"\x1b[2;1H");
    kitty_cmd(&mut t, "a=p,i=1,r=2,C=1,q=2");
    feed(&mut t, b"\x1b[2;3r\x1b[3;1H\n");
    let p = &t.primary.kitty_placements[0];
    assert_eq!((p.rows, p.req_rows, p.src_trim_y), (1, 1, [40.0, 0.0]));
    assert_eq!(drawn_size(&t, 1), [5.0, 20.0]);
}

#[test]
fn region_scroll_keeps_the_width_of_a_rows_scaled_image() {
    let mut t = kitty_terminal();
    // 1×1 px at r=10: drawn 200×200 px over ten rows (1..=10).
    feed(&mut t, &kitty_apc("a=t,f=32,s=1,v=1,i=1,q=2", &[0u8; 4]));
    feed(&mut t, b"\x1b[2;1H");
    kitty_cmd(&mut t, "a=p,i=1,r=10,C=1,q=2");
    assert_eq!(drawn_size(&t, 1), [200.0, 200.0]);
    // Region rows 1..=10: one row leaves the top.
    feed(&mut t, b"\x1b[2;11r\x1b[11;1H\n");
    assert_eq!(t.primary.kitty_placements[0].rows, 9);
    assert_eq!(drawn_size(&t, 1), [200.0, 180.0]);
    // Two rows down: one row passes the bottom.
    feed(&mut t, b"\x1b[2;1H\x1bM\x1bM");
    assert_eq!(t.primary.kitty_placements[0].rows, 8);
    assert_eq!(drawn_size(&t, 1), [200.0, 160.0]);
}

#[test]
fn region_scroll_keeps_the_scale_of_a_columns_and_rows_image() {
    let mut t = kitty_terminal();
    // 1×1 px at c=20,r=10 fills 200×200 px; one clipped row leaves 200×180.
    feed(&mut t, &kitty_apc("a=t,f=32,s=1,v=1,i=1,q=2", &[0u8; 4]));
    feed(&mut t, b"\x1b[2;1H");
    kitty_cmd(&mut t, "a=p,i=1,c=20,r=10,C=1,q=2");
    feed(&mut t, b"\x1b[2;11r\x1b[11;1H\n");
    let p = &t.primary.kitty_placements[0];
    assert_eq!((p.rows, p.req_rows, p.src_trim_y), (9, 9, [0.1, 0.0]));
    assert_eq!(drawn_size(&t, 1), [200.0, 180.0]);
}

#[test]
fn region_scroll_leaves_straddling_and_outside_images_alone() {
    let mut t = kitty_terminal();
    place_tall(&mut t, 1, 3, 0, ""); // rows 0–2, region is rows 0–1
    place_tall(&mut t, 2, 1, 5, ""); // below the region
    feed(&mut t, b"\x1b[1;2r\x1b[2;1H\n\n");
    assert_eq!(tall_state(&t, 1), Some((0, 3, Some([0, 0, 10, 60]))));
    assert_eq!(tall_state(&t, 2), Some((5, 1, Some([0, 0, 10, 20]))));
}

#[test]
fn region_scroll_keeps_rows_below_a_scrollback_recording_region() {
    let mut t = kitty_terminal();
    // A top-anchored region records scrollback, moving the live area down.
    place_tall(&mut t, 1, 1, 2, "");
    place_tall(&mut t, 2, 1, 10, "");
    feed(&mut t, b"\x1b[1;4r\x1b[2S");
    assert_eq!(tall_state(&t, 1), Some((0, 1, Some([0, 0, 10, 20]))));
    assert_eq!(tall_state(&t, 2), Some((10, 1, Some([0, 0, 10, 20]))));
    feed(&mut t, b"\x1b[2S");
    assert_eq!(tall_state(&t, 1), None, "scrolled out of the region");
}

#[test]
fn region_scroll_larger_than_the_region_deletes_inside_images() {
    let mut t = kitty_terminal();
    place_tall(&mut t, 1, 1, 2, "");
    feed(&mut t, b"\x1b[2;5r\x1b[10S");
    assert_eq!(tall_state(&t, 1), None);
}

#[test]
fn insert_and_delete_lines_do_not_move_images() {
    let mut t = kitty_terminal();
    place_tall(&mut t, 1, 1, 2, "");
    feed(&mut t, b"\x1b[2;5r\x1b[3;1H\x1b[M\x1b[L");
    assert_eq!(tall_state(&t, 1), Some((2, 1, Some([0, 0, 10, 20]))));
}

#[test]
fn quota_eviction_drops_the_evicted_images_placements() {
    let mut t = kitty_terminal();
    t.set_kitty_image_limit(10 * 20 * 4);
    let px = [0u8; 10 * 20 * 4];
    feed(&mut t, &kitty_apc("a=T,f=32,s=10,v=20,I=1,C=1,q=2", &px));
    feed(&mut t, &kitty_apc("a=T,f=32,s=10,v=20,I=2,C=1,q=2", &px));
    assert!(t.kitty_images.get(1).is_none(), "id 1 was evicted");
    let placed: Vec<u32> = t.primary.kitty_placements.iter().map(|p| p.image_id).collect();
    assert_eq!(placed, [2]);
    // The smallest free id is 1 again; the new image must not inherit a place.
    t.set_kitty_image_limit(2 * 10 * 20 * 4);
    feed(&mut t, &kitty_apc("a=t,f=32,s=10,v=20,I=7,q=2", &px));
    assert!(t.kitty_images.get(1).is_some(), "id 1 reused");
    assert!(t.kitty_visible_placements().iter().all(|p| p.image_id != 1));
}

#[test]
fn lowering_the_image_limit_drops_the_evicted_images_placements() {
    let mut t = kitty_terminal();
    transmit_cell_image(&mut t, 1, "");
    kitty_cmd(&mut t, "a=p,i=1,q=2");
    t.set_kitty_image_limit(0);
    assert!(t.kitty_images.get(1).is_none());
    assert!(t.primary.kitty_placements.is_empty());
}

#[test]
fn margin_scroll_handles_an_image_wider_than_the_column_range() {
    let mut t = kitty_terminal();
    transmit_cell_image(&mut t, 1, "");
    // Starts inside the margins (col 6) but runs far past the right one.
    feed(&mut t, b"\x1b[6;7H");
    kitty_cmd(&mut t, "a=p,i=1,c=65535,r=1,C=1,q=2");
    feed(&mut t, b"\x1b[?69h\x1b[5;15s\x1b[2;12r\x1b[12;5H\n");
    assert_eq!(placement_at(&t, 1, 0), (6, 5), "straddles the margins: untouched");
}

#[test]
fn a_source_rectangle_past_the_image_is_intersected_at_placement() {
    let mut t = kitty_terminal();
    transmit_cell_image(&mut t, 1, "");
    // y at the coordinate limit leaves nothing of the 10×20 image to show.
    kitty_cmd(&mut t, "a=p,i=1,y=4294967295,h=2,r=2,C=1,q=1");
    assert_eq!(t.pending_writes, b"\x1b_Gi=1;EINVAL:invalid request\x1b\\");
    assert!(t.primary.kitty_placements.is_empty());
}

#[test]
fn region_scroll_leaves_virtual_placements_to_their_placeholders() {
    let mut t = kitty_virtual_terminal();
    put_placeholder(&mut t, 0, 0, 1, &[DIA[0], DIA[0]]);
    put_placeholder(&mut t, 0, 1, 1, &[DIA[1], DIA[0]]);
    feed(&mut t, b"\x1b[1;4r\x1b[4;1H\n");
    let placements = t.kitty_placeholder_placements();
    assert_eq!(placements.len(), 1, "only image row 1 is left on screen");
    assert_eq!(placements[0].grid_y, 0);
    assert_eq!(placements[0].src, Some([0, 20, 10, 20]));
}

#[test]
fn reparenting_a_chain_root_counts_its_descendants_toward_the_cap() {
    let mut t = kitty_parent_terminal();
    let max = crate::screen::KITTY_MAX_RELATIVE_DEPTH as u32;
    let mut parent = (1, 1);
    for n in 1..=max {
        kitty_cmd(
            &mut t,
            &format!("a=p,i=2,p={},P={},Q={},H=1,q=1", 10 + n, parent.0, parent.1),
        );
        parent = (2, 10 + n);
    }
    kitty_cmd(&mut t, "a=p,i=1,p=2,C=1,q=1");
    assert!(t.pending_writes.is_empty());
    // Hanging the full-depth chain under (1, 2) would make it max + 1 deep.
    kitty_cmd(&mut t, "a=p,i=1,p=1,P=1,Q=2");
    assert_eq!(
        t.pending_writes,
        b"\x1b_Gi=1,p=1;ETOODEEP:relative placement chain too deep\x1b\\"
    );
}

#[test]
fn erase_display_removes_a_child_on_screen_whose_parent_is_in_scrollback() {
    let mut t = kitty_terminal();
    transmit_cell_image(&mut t, 1, "");
    transmit_cell_image(&mut t, 2, "");
    kitty_cmd(&mut t, "a=p,i=1,p=1,C=1,q=2");
    kitty_cmd(&mut t, "a=p,i=2,p=2,P=1,Q=1,V=2,q=2");
    feed(&mut t, b"\x1b[24;1H\n");
    assert_eq!(placement_at(&t, 2, 2), (0, 1), "only the child is on screen");
    feed(&mut t, b"\x1b[2J");
    assert!(t.kitty_visible_placements().is_empty());
}

// ── Ghostty 1.4.0 command validation (#13889 / #13933 / #13892 / #14811) ──

#[test]
fn image_id_and_number_together_are_rejected_before_any_action() {
    let mut t = kitty_terminal();
    feed(&mut t, &kitty_apc("a=t,f=24,s=1,v=1,i=31,I=5", &[0u8; 3]));
    assert_eq!(t.pending_writes, b"\x1b_Gi=31,I=5;EINVAL:invalid request\x1b\\");
    assert!(t.kitty_images.get(31).is_none());
    t.pending_writes.clear();
    // `I=` alone: auto id 1 (with `i=` too it would be rejected).
    feed(&mut t, &kitty_apc("a=t,f=32,s=10,v=20,I=7,q=2", &[0u8; 10 * 20 * 4]));
    kitty_cmd(&mut t, "a=p,i=1,I=7,p=3,q=1");
    assert_eq!(t.pending_writes, b"\x1b_Gi=1,I=7,p=3;EINVAL:invalid request\x1b\\");
    assert!(t.primary.kitty_placements.is_empty());
    t.pending_writes.clear();
    kitty_cmd(&mut t, "a=d,d=I,i=1,I=7,q=2");
    assert!(t.pending_writes.is_empty(), "q=2 silences the rejection");
    assert!(t.kitty_images.get(1).is_some(), "the delete never ran");
}

#[test]
fn quiet_values_above_two_suppress_every_reply() {
    let mut t = kitty_terminal();
    feed(&mut t, &kitty_apc("a=t,f=42,i=31,s=1,v=1,q=3", &[0u8; 4]));
    assert!(t.pending_writes.is_empty());
}

#[test]
fn unknown_format_replies_einval_with_the_image_id() {
    let mut t = kitty_terminal();
    feed(&mut t, &kitty_apc("a=q,f=42,i=31,s=1,v=1", &[0u8; 4]));
    assert_eq!(t.pending_writes, b"\x1b_Gi=31;EINVAL:invalid request\x1b\\");
}

#[test]
fn zero_format_is_rgba() {
    let mut t = kitty_terminal();
    feed(&mut t, &kitty_apc("a=t,f=0,i=1,s=1,v=2,q=2", &[0u8; 8]));
    assert!(t.kitty_images.get(1).is_some());
}

#[test]
fn out_of_range_display_flags_are_tolerated() {
    let mut t = kitty_terminal();
    feed(&mut t, &kitty_apc("a=T,f=32,s=10,v=20,i=1,C=2,q=1", &[0u8; 800]));
    assert!(t.pending_writes.is_empty(), "accepted");
    assert_ne!(t.primary.cursor.x, 0, "C=2 moves the cursor like C=0");
    feed(&mut t, &kitty_apc("a=T,f=32,s=10,v=20,i=2,U=2,q=1", &[0u8; 800]));
    assert!(t.pending_writes.is_empty(), "accepted");
    let p = t.primary.kitty_placements.iter().find(|p| p.image_id == 2).unwrap();
    assert!(p.is_virtual, "U=2 is virtual");
}

#[test]
fn file_size_is_an_exact_byte_count() {
    let dir = std::env::temp_dir().join(format!("noa-kitty-s-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("image.data");
    std::fs::write(&path, [1u8, 2, 3, 4, 5, 6]).unwrap();
    let path = std::fs::canonicalize(&path).unwrap();
    let mut b64 = Vec::new();
    crate::osc::encode_base64(path.to_str().unwrap().as_bytes(), &mut b64);
    let cmd = |ctrl: &str| {
        let mut out = format!("\x1b_G{ctrl};").into_bytes();
        out.extend_from_slice(&b64);
        out.extend_from_slice(b"\x1b\\");
        out
    };
    let mut t = kitty_terminal();
    feed(&mut t, &cmd("a=t,t=f,f=24,s=1,v=1,S=3,O=3,i=1,q=1"));
    assert_eq!(&*t.kitty_images.get(1).unwrap().rgba, &[4, 5, 6, 255]);
    // Fewer than S bytes remain past the offset: the read fails.
    feed(&mut t, &cmd("a=t,t=f,f=24,s=1,v=1,S=3,O=4,i=2,q=1"));
    assert_eq!(t.pending_writes, b"\x1b_Gi=2;ENODATA:data size mismatch\x1b\\");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_non_direct_transmit_ends_a_chunked_load_and_runs_on_its_own() {
    let dir = std::env::temp_dir().join(format!("noa-kitty-mid-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("image.data");
    std::fs::write(&path, [7u8, 8, 9]).unwrap();
    let path = std::fs::canonicalize(&path).unwrap();
    let mut b64 = Vec::new();
    crate::osc::encode_base64(path.to_str().unwrap().as_bytes(), &mut b64);
    let mut t = kitty_terminal();
    kitty_cmd(&mut t, "a=t,f=24,s=1,v=1,i=1,m=1,q=2;AAAA");
    let mut file_cmd = b"\x1b_Ga=t,t=f,f=24,s=1,v=1,i=2,q=1;".to_vec();
    file_cmd.extend_from_slice(&b64);
    file_cmd.extend_from_slice(b"\x1b\\");
    feed(&mut t, &file_cmd);
    assert_eq!(&*t.kitty_images.get(2).unwrap().rgba, &[7, 8, 9, 255]);
    assert!(t.pending_writes.is_empty(), "its own q=1 applies");
    assert!(t.kitty_images.get(1).is_none(), "the interrupted load is dropped");
    std::fs::remove_dir_all(&dir).unwrap();
}

// ── Cancelled / aborted APC and OSC are discarded (#14453 / #14812) ──

#[test]
fn an_over_limit_apc_is_dropped_without_a_reply_or_touching_a_chunked_load() {
    // Ghostty 1.4.0 caps a Kitty APC's payload at 65 MiB and ignores one
    // over it, so the chunked load around it still completes.
    let mut t = kitty_terminal();
    kitty_cmd(&mut t, "a=t,f=24,s=1,v=2,i=5,m=1;AAAA");
    let mut oversized = b"\x1b_Ga=t,i=9;".to_vec();
    oversized.extend(std::iter::repeat_n(b'A', 65 * (1 << 20) + 1));
    oversized.extend_from_slice(b"\x1b\\");
    feed(&mut t, &oversized);
    assert!(t.pending_writes.is_empty(), "no reply to the dropped APC");
    kitty_cmd(&mut t, "m=0;AAAA");
    assert!(t.kitty_images.get(9).is_none());
    assert_eq!(&*t.kitty_images.get(5).unwrap().rgba, &[0, 0, 0, 255, 0, 0, 0, 255]);
    assert_eq!(t.pending_writes, b"\x1b_Gi=5;OK\x1b\\");
}

#[test]
fn cancelled_or_aborted_apc_is_discarded() {
    for ending in [&b"\x18"[..], b"\x1a", b"\x9b"] {
        let mut t = kitty_terminal();
        let mut bytes = b"\x1b_Ga=t,f=24,s=1,v=1,i=7;AAAA".to_vec();
        bytes.extend_from_slice(ending);
        // A late ST must not revive the abandoned string.
        bytes.extend_from_slice(b"\x1b\\");
        feed(&mut t, &bytes);
        assert!(t.kitty_images.get(7).is_none(), "ending {ending:?}");
        assert!(t.pending_writes.is_empty(), "ending {ending:?}");
    }
}

#[test]
fn cancelled_osc_is_discarded() {
    for ending in [b'\x18', b'\x1a'] {
        let mut t = kitty_terminal();
        feed(&mut t, &[b"\x1b]2;title".as_slice(), &[ending]].concat());
        assert_eq!(t.title, "", "ending {ending:#x}");
    }
}

#[test]
fn query_with_invalid_image_data_reports_the_error() {
    let mut t = kitty_terminal();
    // Two bytes for a 1×1 RGB image: truncated.
    feed(&mut t, &kitty_apc("a=q,f=24,s=1,v=1,i=31", &[0u8; 2]));
    assert_eq!(t.pending_writes, b"\x1b_Gi=31;ENODATA:data size mismatch\x1b\\");
}

#[test]
fn chunked_replies_keep_the_first_chunks_identifiers() {
    let mut t = kitty_terminal();
    // 1×2 RGB, sent as two 3-byte chunks.
    kitty_cmd(&mut t, "a=T,f=24,s=1,v=2,I=9,p=4,m=1;AAAA");
    kitty_cmd(&mut t, "m=0;AAAA");
    assert_eq!(t.pending_writes, b"\x1b_Gi=1,I=9,p=4;OK\x1b\\");
    t.pending_writes.clear();
    // An invalid final payload is still reported against the first chunk.
    kitty_cmd(&mut t, "a=t,f=24,s=1,v=2,i=5,m=1;AAAA");
    kitty_cmd(&mut t, "m=0;!!!!");
    assert_eq!(t.pending_writes, b"\x1b_Gi=5;EINVAL:invalid request\x1b\\");
}

// ── Placement pixel geometry (Ghostty 1.4.0 #13890 / #13891) ──

/// Drawn `[w, h]` of image `id`'s visible placement, rounded like Ghostty's
/// integer `pixelSize`, in `kitty_terminal`'s 10×20 px cells.
fn drawn_size(t: &Terminal, id: u32) -> [f64; 2] {
    let p = t
        .kitty_visible_placements()
        .into_iter()
        .find(|p| p.image_id == id)
        .expect("placement is visible");
    let [_, _, w, h] = p.src.expect("explicit source");
    let [trim_top, trim_bottom] = p.src_trim_y.map(f64::from);
    crate::kitty_image_size(
        [f64::from(w), f64::from(h) - trim_top - trim_bottom],
        [p.req_cols, p.req_rows],
        [10.0, 20.0],
        [f64::from(p.cell_x_off), f64::from(p.cell_y_off)],
    )
    .map(f64::round)
}

#[test]
fn image_size_formula_matches_ghostty() {
    use crate::kitty_image_size as size;
    // "aspect ratio calculation when only columns or rows specified"
    assert_eq!(size([16.0, 9.0], [10, 0], [10.0, 20.0], [0.0; 2]).map(f64::round), [100.0, 56.0]);
    assert_eq!(size([16.0, 9.0], [0, 5], [10.0, 20.0], [0.0; 2]).map(f64::round), [178.0, 100.0]);
    // "cell offsets stay within explicit destination rectangle"
    assert_eq!(size([4.0, 3.0], [2, 1], [10.0, 20.0], [3.0, 4.0]), [17.0, 16.0]);
    // No c= / r=: the source keeps its own size.
    assert_eq!(size([15.0, 30.0], [0, 0], [10.0, 20.0], [5.0, 5.0]), [15.0, 30.0]);
}

#[test]
fn an_image_without_c_or_r_keeps_its_pixel_size() {
    let mut t = kitty_terminal();
    feed(&mut t, &kitty_apc("a=T,f=32,s=15,v=30,i=1,C=1,q=2", &[0u8; 15 * 30 * 4]));
    assert_eq!(drawn_size(&t, 1), [15.0, 30.0]);
    let p = &t.primary.kitty_placements[0];
    assert_eq!((p.cols, p.rows), (2, 2));
}

#[test]
fn columns_alone_scale_the_rows_by_aspect_ratio() {
    let mut t = kitty_terminal();
    feed(&mut t, &kitty_apc("a=T,f=32,s=16,v=9,i=1,c=10,C=1,q=2", &[0u8; 16 * 9 * 4]));
    assert_eq!(drawn_size(&t, 1), [100.0, 56.0]);
    let p = &t.primary.kitty_placements[0];
    assert_eq!((p.cols, p.rows), (10, 3), "56 px tall spans three 20 px rows");
}

#[test]
fn a_crop_past_the_image_is_intersected_before_sizing() {
    let mut t = kitty_terminal();
    transmit_cell_image(&mut t, 1, "");
    // 8×8 at (8, 7) of the 10×20 image leaves 2×8; two columns keep 2:8.
    kitty_cmd(&mut t, "a=p,i=1,x=8,y=7,w=8,h=8,c=2,C=1,q=2");
    let p = &t.primary.kitty_placements[0];
    assert_eq!(p.src, Some([8, 7, 2, 8]));
    assert_eq!(drawn_size(&t, 1), [20.0, 80.0]);
    assert_eq!((p.cols, p.rows), (2, 4));
}

#[test]
fn cell_offsets_are_clamped_and_come_off_the_requested_cells() {
    // "kittygfx display clamps cell offsets"
    let mut t = kitty_terminal();
    feed(&mut t, &kitty_apc("a=T,f=24,i=1,s=1,v=1,c=2,r=1,X=99,Y=99,C=1,q=2", &[0u8; 3]));
    let p = &t.primary.kitty_placements[0];
    assert_eq!((p.cell_x_off, p.cell_y_off), (9, 19));
    assert_eq!(drawn_size(&t, 1), [11.0, 1.0]);
    assert_eq!((p.cols, p.rows), (2, 1));
}

#[test]
fn an_offset_widens_the_span_of_a_native_size_image() {
    let mut t = kitty_terminal();
    // 10 px wide from x offset 5 reaches into a second column.
    feed(&mut t, &kitty_apc("a=T,f=32,s=10,v=20,i=1,X=5,C=1,q=2", &[0u8; 800]));
    let p = &t.primary.kitty_placements[0];
    assert_eq!((p.cols, p.rows), (2, 1));
}

#[test]
fn region_scroll_clips_a_native_size_image_by_whole_cells_and_keeps_its_offset() {
    let mut t = kitty_terminal();
    // 10×30 px from y offset 5: 35 px, two 20 px rows (2 and 3).
    feed(&mut t, &kitty_apc("a=t,f=32,s=10,v=30,i=1,q=2", &[0u8; 10 * 30 * 4]));
    feed(&mut t, b"\x1b[3;1H");
    kitty_cmd(&mut t, "a=p,i=1,Y=5,C=1,q=2");
    // Region rows 2..=5; one scroll pushes the first row past the top.
    feed(&mut t, b"\x1b[3;6r\x1b[6;1H\n");
    let p = &t.primary.kitty_placements[0];
    assert_eq!(p.src, Some([0, 20, 10, 10]), "one whole 20 px cell cropped");
    assert_eq!((p.rows, p.cell_y_off), (1, 5));
    assert_eq!(tall_state(&t, 1).map(|(y, ..)| y), Some(2));
}

#[test]
fn a_cell_size_change_recomputes_the_span_of_a_native_size_image() {
    let mut t = kitty_terminal();
    // 10×80 px: four 20 px rows.
    feed(&mut t, &kitty_apc("a=T,f=32,s=10,v=80,i=1,C=1,q=2", &[0u8; 10 * 80 * 4]));
    // c= and r= together pin the span whatever the cell size.
    feed(&mut t, &kitty_apc("a=T,f=32,s=10,v=80,i=2,c=1,r=2,C=1,q=2", &[0u8; 10 * 80 * 4]));
    t.set_pixel_metrics(5, 10, 100, 240);
    let span = |id: u32| {
        let p = t.primary.kitty_placements.iter().find(|p| p.image_id == id).unwrap();
        (p.cols, p.rows, p.cell_px[1])
    };
    assert_eq!(span(1), (2, 8, 10), "80 px now spans eight 10 px rows");
    assert_eq!(span(2), (1, 2, 10));
    // Four rows up, half the image is still on screen.
    feed(&mut t, b"\x1b[24;1H\n\n\n\n");
    assert_eq!(tall_state(&t, 1).map(|(y, rows, _)| (y, rows)), Some((-4, 8)));
}

#[test]
fn bottom_clip_uses_the_offset_clamped_into_the_current_cell() {
    let mut t = kitty_terminal();
    feed(&mut t, b"\x1b[3;1H");
    feed(&mut t, &kitty_apc("a=T,f=32,s=10,v=20,i=1,Y=19,C=1,q=2", &[0u8; 800]));
    // 10 px cells: the offset takes effect as 9 px, so the image spans
    // 20 + 9 px = three rows (2..=4).
    t.set_pixel_metrics(10, 10, 200, 240);
    assert_eq!(t.primary.kitty_placements[0].rows, 3);
    // Region rows 2..=4; RI pushes the last row past the bottom.
    feed(&mut t, b"\x1b[3;5r\x1b[3;1H\x1bM");
    let p = &t.primary.kitty_placements[0];
    assert_eq!((p.rows, p.src), (2, Some([0, 0, 10, 11])), "20 px of rows less the 9 px offset");
}

#[test]
fn region_scroll_clips_a_columns_scaled_image_by_its_scale() {
    let mut t = kitty_terminal();
    // 10×80 px at c=2: drawn 20×160 px over eight rows (2..=9).
    feed(&mut t, &kitty_apc("a=t,f=32,s=10,v=80,i=1,q=2", &[0u8; 10 * 80 * 4]));
    feed(&mut t, b"\x1b[3;1H");
    kitty_cmd(&mut t, "a=p,i=1,c=2,C=1,q=2");
    assert_eq!(drawn_size(&t, 1), [20.0, 160.0]);
    // Region rows 2..=9: one scroll up crops one 20 px row = 10 source px.
    feed(&mut t, b"\x1b[3;10r\x1b[10;1H\n");
    assert_eq!(t.primary.kitty_placements[0].src_trim_y, [10.0, 0.0]);
    assert_eq!(drawn_size(&t, 1), [20.0, 140.0]);
    // Two rows down: one row passes the bottom, leaving six rows = 120 px.
    feed(&mut t, b"\x1b[3;1H\x1bM\x1bM");
    let p = &t.primary.kitty_placements[0];
    assert_eq!((p.rows, p.src_trim_y), (6, [10.0, 10.0]));
    assert_eq!(drawn_size(&t, 1), [20.0, 120.0]);
}

#[test]
fn region_scroll_clips_a_strongly_upscaled_image_by_a_fraction_of_a_source_pixel() {
    let mut t = kitty_terminal();
    // 1×2 px at c=10: drawn 100×200 px over ten rows (1..=10).
    feed(&mut t, &kitty_apc("a=t,f=32,s=1,v=2,i=1,q=2", &[0u8; 2 * 4]));
    feed(&mut t, b"\x1b[2;1H");
    kitty_cmd(&mut t, "a=p,i=1,c=10,C=1,q=2");
    assert_eq!(drawn_size(&t, 1), [100.0, 200.0]);
    // Region rows 1..=10: one row (0.2 source px) leaves the top.
    feed(&mut t, b"\x1b[2;11r\x1b[11;1H\n");
    let p = &t.primary.kitty_placements[0];
    assert_eq!(p.rows, 9);
    assert_eq!(drawn_size(&t, 1), [100.0, 180.0]);
    // Two rows down: one row passes the bottom, leaving eight rows = 160 px.
    feed(&mut t, b"\x1b[2;1H\x1bM\x1bM");
    let p = &t.primary.kitty_placements[0];
    assert_eq!(p.rows, 8);
    assert_eq!(drawn_size(&t, 1), [100.0, 160.0]);
}
