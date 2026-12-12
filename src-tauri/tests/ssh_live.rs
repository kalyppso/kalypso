//! Against a real OpenSSH server. Ignored by default; run with
//! `KALYPSO_TEST_SSH=host:port KALYPSO_TEST_SSH_USER=u KALYPSO_TEST_SSH_KEY=/path cargo test --test ssh_live -- --ignored`.

use kalypso_lib::servers::{self, ServerInput};
use kalypso_lib::store::Db;
use kalypso_lib::vault::Vault;

fn env(k: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| panic!("set {k}"))
}

#[tokio::test]
#[ignore]
async fn a_real_server_is_checked_pinned_and_reached_through_a_jump_host() {
    let (host, port) = env("KALYPSO_TEST_SSH").rsplit_once(':').map(|(h, p)| (h.to_string(), p.parse::<u16>().unwrap())).unwrap();
    let key = std::fs::read_to_string(env("KALYPSO_TEST_SSH_KEY")).unwrap();
    let db = Db::open_in_memory().unwrap();
    let vault = Vault::ephemeral();
    db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work');")?)).unwrap();
    vault.create_ns_key(&db, "work").unwrap();
    let input = |name: &str, via: Option<String>| ServerInput {
        name: name.into(),
        host: host.clone(),
        port: Some(port),
        user: env("KALYPSO_TEST_SSH_USER"),
        auth: "key".into(),
        secret: Some(key.clone()),
        via,
        ..Default::default()
    };
    let s = servers::save(&db, &vault, "work", input("box", None)).unwrap();

    let c = kalypso_lib::ssh::check(&db, &vault, &s).await;
    assert_eq!(c.status, "up", "{}", c.reason);
    assert!(c.host_key.as_deref().unwrap().starts_with("SHA256:"));
    assert!(!c.os.as_deref().unwrap().is_empty() && !c.arch.as_deref().unwrap().is_empty(), "{c:?}");
    servers::record(&db, &s, &c).unwrap();
    println!("{c:?}");

    // Pinned: the same key is fine again.
    let s = servers::get(&db, "work", &s.id).unwrap();
    assert_eq!(kalypso_lib::ssh::check(&db, &vault, &s).await.status, "up");

    // Through a jump host (the same machine, reached through itself).
    let hop = servers::save(
        &db,
        &vault,
        "work",
        ServerInput { host: "127.0.0.1".into(), port: Some(2222), ..input("inner", Some(s.id.clone())) },
    )
    .unwrap();
    let c = kalypso_lib::ssh::check(&db, &vault, &hop).await;
    assert_eq!(c.status, "up", "through the jump host: {}", c.reason);

    // Another key pinned: refused before logging in.
    db.with(|c| Ok(c.execute("UPDATE servers SET host_key = 'SHA256:not-this-one' WHERE id = ?1", [&s.id])?)).unwrap();
    let s = servers::get(&db, "work", &s.id).unwrap();
    let c = kalypso_lib::ssh::check(&db, &vault, &s).await;
    assert_eq!(c.status, "host_key_changed", "{}", c.reason);
    println!("{}", c.reason);

    // A wrong key is refused.
    let other = servers::save(&db, &vault, "work", ServerInput { user: "nobody".into(), ..input("wrong-user", None) }).unwrap();
    let c = kalypso_lib::ssh::check(&db, &vault, &other).await;
    assert_eq!(c.status, "down");
    println!("{}", c.reason);
}
