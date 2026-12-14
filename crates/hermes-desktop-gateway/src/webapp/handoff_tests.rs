use super::*;

fn with(pairs: &[(header::HeaderName, &str)]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in pairs {
        headers.append(name, value.parse().unwrap());
    }
    headers
}

#[test]
fn an_own_origin_is_a_loopback_host_on_this_port_not_whatever_host_is_sent() {
    let (host, origin) = (header::HOST, header::ORIGIN);
    for name in ["127.0.0.1:9120", "localhost:9120", "[::1]:9120"] {
        let pair = with(&[
            (host.clone(), name),
            (origin.clone(), &format!("http://{name}")),
        ]);
        assert!(own_origin(&pair, 9120), "{name}");
        assert!(origin_absent_or_own(&pair, 9120), "{name}");
    }
    // A rebinding page sends its own name as both Host and Origin: refused without relying on
    // the Host guard in front.
    for name in [
        "evil.example:9120",
        "127.0.0.1:9121",
        "127.0.0.2:9120",
        "localhost",
    ] {
        let pair = with(&[
            (host.clone(), name),
            (origin.clone(), &format!("http://{name}")),
        ]);
        assert!(!own_origin(&pair, 9120), "{name}");
        assert!(!origin_absent_or_own(&pair, 9120), "{name}");
    }
    let foreign = with(&[
        (host.clone(), "127.0.0.1:9120"),
        (origin.clone(), "http://evil.example"),
    ]);
    assert!(!own_origin(&foreign, 9120));
    let absent = with(&[(host.clone(), "127.0.0.1:9120")]);
    assert!(!own_origin(&absent, 9120));
    assert!(origin_absent_or_own(&absent, 9120));
    let twice = with(&[
        (host, "127.0.0.1:9120"),
        (origin.clone(), "http://127.0.0.1:9120"),
        (origin, "http://127.0.0.1:9120"),
    ]);
    assert!(!own_origin(&twice, 9120));
}

#[test]
fn a_random_token_is_43_url_safe_characters_and_fresh() {
    let token = random_token();
    assert_eq!(token.len(), 43);
    assert!(token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    assert_ne!(token, random_token());
}

#[test]
fn a_ticket_is_spent_once_and_only_as_its_kind() {
    let tickets = Tickets::default();
    let window = tickets.mint(Kind::Window, 1).unwrap();
    assert_eq!(
        tickets.take_socket(&window),
        None,
        "a window ticket opens no socket"
    );
    assert_eq!(tickets.take_handoff(&window, || true), Some(1));
    assert_eq!(tickets.take_handoff(&window, || true), None);
    let socket = tickets.mint(Kind::Socket, 1).unwrap();
    assert_eq!(tickets.take_handoff(&socket, || true), None);
    assert_eq!(tickets.take_socket(&socket), Some(1));
    assert_eq!(tickets.take_socket(&socket), None);
}

#[test]
fn a_refused_launch_redeemer_leaves_the_ticket_for_the_real_browser() {
    let tickets = Tickets::default();
    let launch = tickets.mint(Kind::Launch, 1).unwrap();
    assert_eq!(tickets.take_handoff(&launch, || false), None);
    assert_eq!(tickets.take_handoff(&launch, || true), Some(1));
    // A printed ticket needs no peer check.
    let printed = tickets.mint(Kind::Printed, 1).unwrap();
    assert_eq!(tickets.take_handoff(&printed, || false), Some(1));
}

#[test]
fn retiring_a_generation_voids_its_tickets_and_pending_ones_are_capped() {
    let tickets = Tickets::default();
    let old = tickets.mint(Kind::Window, 1).unwrap();
    assert_eq!(tickets.rotate(|| Ok(2)).unwrap(), 2);
    assert_eq!(tickets.take_handoff(&old, || true), None);
    for _ in 0..MAX_HANDOFF {
        tickets.mint(Kind::Window, 2).unwrap();
    }
    assert!(tickets.mint(Kind::Launch, 2).is_err());
    assert!(
        tickets.mint(Kind::Socket, 2).is_ok(),
        "socket tickets have their own cap"
    );
}

/// A batch mints every ticket it asks for or none: one the store cannot hold rolls back those
/// already minted. Each is spent once, and a stale generation mints nothing.
#[test]
fn a_batch_mints_all_its_tickets_or_none() {
    let tickets = Tickets::default();
    for _ in 0..MAX_SOCKET - 4 {
        tickets.mint(Kind::Socket, 1).unwrap();
    }
    let refused = tickets.mint_current_many(Kind::Socket, 1, 5, || 1);
    assert!(matches!(refused, Some(Err(_))), "past the cap");
    let batch = tickets
        .mint_current_many(Kind::Socket, 1, 4, || 1)
        .unwrap()
        .unwrap();
    assert_eq!(batch.len(), 4, "the refused batch left nothing behind");
    for ticket in &batch {
        assert_eq!(tickets.take_socket(ticket), Some(1));
        assert_eq!(tickets.take_socket(ticket), None);
    }
    assert_eq!(tickets.mint_current_many(Kind::Socket, 1, 1, || 2), None);
}

/// The generation check and the rotation each run inside the tickets lock, so a sign-out
/// cannot land between a mint's check and its insert.
#[test]
fn minting_for_a_generation_and_rotating_share_one_lock() {
    let tickets = Tickets::default();
    let held = || tickets.issued.try_lock().is_err();
    let minted = tickets.mint_current(Kind::Socket, 1, || {
        assert!(held(), "the generation is read under the lock");
        1
    });
    assert!(matches!(minted, Some(Ok(_))));
    let old = tickets.mint(Kind::Window, 1).unwrap();
    let rotated = tickets.rotate(|| {
        assert!(held(), "the credential rotates under the lock");
        Ok(2)
    });
    assert_eq!(rotated.unwrap(), 2);
    assert_eq!(tickets.take_handoff(&old, || true), None);
    assert_eq!(tickets.mint_current(Kind::Socket, 1, || 2), None);
    let kept = tickets.mint(Kind::Window, 2).unwrap();
    assert!(tickets
        .rotate(|| Err(std::io::Error::other("disk full")))
        .is_err());
    assert_eq!(tickets.take_handoff(&kept, || true), Some(2));
}

#[test]
fn the_proc_table_row_joining_both_ends_gives_the_uid() {
    // 127.0.0.1:40000 -> 127.0.0.1:9120 owned by uid 1000, and the reverse row by 0.
    let local = format!("{:08X}", u32::from_ne_bytes([127, 0, 0, 1]));
    let table = format!(
        "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid\n\
         0: {local}:9C40 {local}:23A0 01 00000000:00000000 00:00000000 00000000  1000 0 1\n\
         1: {local}:23A0 {local}:9C40 01 00000000:00000000 00:00000000 00000000     0 0 2\n"
    );
    let lo = IpAddr::from([127, 0, 0, 1]);
    assert_eq!(uid_in_table(&table, ((lo, 40000), (lo, 9120))), Some(1000));
    assert_eq!(uid_in_table(&table, ((lo, 9120), (lo, 40000))), Some(0));
    assert_eq!(uid_in_table(&table, ((lo, 1), (lo, 9120))), None);

    // IPv6 16-byte address row and malformed 8-byte address row.
    let v6 = format!(
        "{:08X}{:08X}{:08X}{:08X}",
        0u32,
        0u32,
        0u32,
        u32::from_ne_bytes([0, 0, 0, 1])
    );
    let v6_table = format!(
        "  sl  local_address rem_address st tx rx tr tm ret uid\n\
         0: {v6}:9C40 {v6}:23A0 01 00:00 00:00 00 42 0 1\n\
         1: 0100007F0100007F:9C40 {v6}:23A0 01 00:00 00:00 00 42 0 2\n"
    );
    let lo6: IpAddr = "::1".parse().unwrap();
    assert_eq!(
        uid_in_table(&v6_table, ((lo6, 40000), (lo6, 9120))),
        Some(42)
    );
    assert_eq!(row_address("0100007F0100007F:9C40"), None);

    // Missing proc table is skipped; live loopback connection resolves to our uid on Linux
    // (where `/proc/net/tcp*` exists; on macOS and Windows `loopback_peer_uid` returns None).
    let dummy: SocketAddr = "127.0.0.1:1".parse().unwrap();
    assert_eq!(
        peer_uid_in_tables(&["/nonexistent/proc/net/tcp"], dummy, dummy),
        None
    );
    #[cfg(target_os = "linux")]
    {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = listener.local_addr().unwrap();
        let stream = std::net::TcpStream::connect(server).unwrap();
        let client = stream.local_addr().unwrap();
        // SAFETY: getuid has no preconditions and cannot fail.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let uid = unsafe { libc::getuid() };
        assert_eq!(loopback_peer_uid(client, server), Some(uid));
    }
    assert_eq!(loopback_peer_uid(dummy, dummy), None);
}

#[test]
fn ipv4_mapped_addresses_match_their_ipv4_rows() {
    let mapped: SocketAddr = "[::ffff:127.0.0.1]:5".parse().unwrap();
    assert_eq!(normal(mapped).0, IpAddr::from([127, 0, 0, 1]));
}

#[test]
fn handoff_pages_carry_no_credential_and_a_nonce_policy() {
    let (html, policy) = handoff_page("Opening Hermes", "Opening", LAUNCH_SCRIPT);
    assert!(html.contains("const basePath = \"\";"));
    let nonce = policy
        .split("'nonce-")
        .nth(1)
        .and_then(|r| r.split('\'').next())
        .unwrap();
    assert!(html.contains(&format!("nonce=\"{nonce}\"")));
    assert!(policy.contains("frame-ancestors 'none'"));
}
