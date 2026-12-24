#[cfg(test)]
use std::thread::yield_now;

use super::*;

// Drive the normal refresh timer without sleeping ten seconds between pulls.
fn refresh<const N: usize>(sessions: &mut [&mut Session; N], links: &mut [Network; N]) {
    for s in &mut *sessions {
        s.network.enabled = Some(true);
        s.network.refresh = None;
    }
    let start = Instant::now();
    loop {
        for (s, link) in sessions.iter_mut().zip(&mut *links) {
            s.poll_network(link);
        }
        if sessions
            .iter()
            .all(|s| s.network.pending.is_empty() && s.network.queue.is_empty())
        {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "workspace calls did not drain");
        sleep(Duration::from_millis(1));
    }
}

#[test]
fn late_catalog_cannot_bring_a_disconnected_project_back_online() -> Result<()> {
    let [mut link] = Network::mesh(["A"]);
    let mut s = Session::default();
    s.new_scratch();
    s.network.enabled = Some(true);
    s.network.peers = vec![("B".into(), "B".into())];
    // The last reply is already in transit when discovery publishes the empty peer set.
    let slots = link.available_slots();
    let id = link.local_response(|| {
        Ok(Response::Projects(vec![Listing {
            id: "book".into(),
            name: "Book".into(),
            recent: false,
            root: None,
        }]))
    })?;
    s.network
        .pending
        .insert(id, Call::background_for("B", Op::Projects, Args::Empty {}));
    let start = Instant::now();
    while link.available_slots() < slots {
        s.poll_network(&mut link);
        assert!(start.elapsed() < Duration::from_secs(5));
        yield_now();
    }
    assert!(s.network.peers.is_empty());
    assert!(s.network.projects.is_empty());
    assert!(s.network.pending.is_empty());
    Ok(())
}

#[test]
fn relay_preserves_scratch_history_when_the_writer_and_reader_never_overlap() -> Result<()> {
    let dir = temp_project()?;
    let [a_db, b_db, c_db] = ["a.sqlite", "b.sqlite", "c.sqlite"].map(|name| dir.path().join(name));
    let mut a = Session::open_locked(&a_db, vec![], |_| {})?;
    let mut b = Session::open_locked(&b_db, vec![], |_| {})?;
    let mut c = Session::open_locked(&c_db, vec![], |_| {})?;
    a.active().replace(0, 0, "春");
    let id = a.active().persistent_document_id().unwrap().to_owned();
    let first = a.scratch_snapshot()?;
    refresh(&mut [&mut a, &mut b], &mut Network::mesh(["A", "B"]));
    assert_eq!(b.scratch_snapshot()?, first);
    b.persist(&b_db)?;
    drop(b);
    let mut b = Session::open_locked(&b_db, vec![], |_| {})?;
    let mut bc = Network::mesh(["B", "C"]);
    refresh(&mut [&mut b, &mut c], &mut bc);
    assert_eq!(c.scratch_snapshot()?, first);
    let draft = c
        .all_tabs_mut()
        .find(|e| e.persistent_document_id() == Some(&id))
        .unwrap();
    draft.replace(0, "春".len(), "春の海");
    let second = c.scratch_snapshot()?;
    assert_eq!(second["drafts"][&id]["nodes"].as_array().unwrap().len(), 2);
    refresh(&mut [&mut b, &mut c], &mut bc);
    drop(bc);
    assert_eq!(b.scratch_snapshot()?, second);
    refresh(&mut [&mut a, &mut b], &mut Network::mesh(["A", "B"]));
    assert_eq!(a.active().buffer.text(), "春の海");
    assert_eq!(a.scratch_snapshot()?, second);

    // Rejoin with two routes to the same revisions and an independent new draft.
    b.new_scratch();
    b.active().replace(0, 0, "灯台");
    let expected = b.scratch_snapshot()?;
    let mut mesh = Network::mesh(["A", "B", "C"]);
    for _ in 0..3 {
        refresh(&mut [&mut a, &mut b, &mut c], &mut mesh);
    }
    for s in [&a, &b, &c] {
        assert_eq!(s.scratch_snapshot()?, expected);
        assert_eq!(s.all_tabs().filter(|e| !e.buffer.text().is_empty()).count(), 2);
    }
    Ok(())
}

#[test]
#[ignore = "accelerated three-editor stress run: 24 hours of ten-second refreshes"]
fn repeated_reconnects_drain_every_refresh_and_preserve_history() -> Result<()> {
    let dir = temp_project()?;
    let mut a = Session::open_locked(&dir.path().join("a.sqlite"), vec![], |_| {})?;
    let mut b = Session::open_locked(&dir.path().join("b.sqlite"), vec![], |_| {})?;
    let mut c = Session::open_locked(&dir.path().join("c.sqlite"), vec![], |_| {})?;
    let start = Instant::now();
    for hour in 0..24 {
        let mut links = Network::mesh(["A", "B", "C"]);
        let slots = links[0].available_slots();
        let text = format!("海 {hour}");
        let len = a.active().buffer.text().len();
        a.active().replace(0, len, &text);
        let expected = a.scratch_snapshot()?;
        for _ in 0..360 {
            refresh(&mut [&mut a, &mut b, &mut c], &mut links);
            for s in [&a, &b, &c] {
                assert!(s.network.scratch_jobs.is_empty());
                assert_eq!(s.network.peers.len(), 2);
            }
        }
        for (s, link) in [&a, &b, &c].into_iter().zip(&links) {
            assert_eq!(s.scratch_snapshot()?, expected);
            assert_eq!(s.network.scratch_ack.len(), 2);
            assert_eq!(link.available_slots(), slots);
        }
        eprintln!("{} refreshes in {:?}", (hour + 1) * 360, start.elapsed());
    }
    Ok(())
}
