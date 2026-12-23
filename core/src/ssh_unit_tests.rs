// SPDX-License-Identifier: MPL-2.0
/// The desktop's session against a head unit, a simulated one (NBTFoundry/simulator) or a real one:
///
///   NBT_TEST_UNIT_PORT=2222 NBT_TEST_UNIT_PASSWORD=… NBT_TEST_UNIT=linux3.12-armv7hf \
///   NBT_TEST_UNIT_RELEASE=manager.nbtr NBT_TEST_UNIT_KEY=manager-public.pem \
///   NBT_TEST_UNIT_STEPS=install,collect,update,system-log,remove \
///   cargo test -p nbt-installer-core actions_on_a_head_unit -- --ignored --nocapture
///
/// `NBT_TEST_UNIT_HOST` is 127.0.0.1 when unset. `restart` restarts the unit and ends the session.
#[test]
#[ignore = "requires a head unit: NBT_TEST_UNIT_PORT and the variables above"]
fn actions_on_a_head_unit() {
    let given = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    let file = |name: &str| -> &'static [u8] { Vec::leak(std::fs::read(given(name)).unwrap()) };
    let unit = unit::by_platform(&given("NBT_TEST_UNIT")).expect("NBT_TEST_UNIT: a platform");
    let (send, receive) = mpsc::channel();
    let commands = start(
        Settings {
            host: std::env::var("NBT_TEST_UNIT_HOST").unwrap_or_else(|_| "127.0.0.1".into()),
            port: given("NBT_TEST_UNIT_PORT").parse().unwrap(),
            user: "root".into(),
            password: Zeroizing::new(given("NBT_TEST_UNIT_PASSWORD")),
            gateway: None,
            unit,
        },
        send,
    );
    // Prints what the window's log would, until `end` gives the outcome.
    let until = |end: &dyn Fn(&Event) -> Option<bool>| loop {
        let event = receive.recv_timeout(Duration::from_secs(600)).unwrap();
        match &event {
            Event::Message(text) => println!("{text}"),
            Event::Note(text) | Event::Detail(text) => println!("{text}"),
            Event::Phase { index, count, label, .. } => println!("[{}/{count}] {label}", index + 1),
            Event::Unit(found) => assert_eq!(*found, unit),
            Event::RestartNeeded => println!("(restart needed)"),
            Event::BenchFinished { message, .. } => println!("{message}"),
            Event::Collected(report) => println!("{}", String::from_utf8_lossy(report)),
            Event::LogFetched { data, .. } => println!("{} bytes of log", data.len()),
            _ => {}
        }
        if let Some(ok) = end(&event) {
            break ok;
        }
        if let Event::Finished(message) = event {
            panic!("{message}");
        }
    };
    assert!(until(&|event| match event {
        Event::Target(ok) => Some(*ok),
        _ => None,
    }));
    for step in given("NBT_TEST_UNIT_STEPS").split(',') {
        println!("=== {step}");
        let bench = |action| Command::Bench { action, test_app: None };
        let release = || {
            let (release, key) = (file("NBT_TEST_UNIT_RELEASE"), file("NBT_TEST_UNIT_KEY"));
            let read = crate::release::verify(release, key, None).unwrap();
            let launcher: &'static [u8] =
                Vec::leak(crate::release::launcher(release, &read).unwrap().into_owned());
            (release, key, launcher, crate::release::hash_hex(release), read)
        };
        let command = match step {
            "install" => {
                let (release, key, launcher, sha256, read) = release();
                Command::Install { unit: read.unit, launcher, release, key, sha256, compatibility: read.compatibility }
            }
            "update" => {
                let (release, _, launcher, sha256, read) = release();
                Command::Update { unit: read.unit, launcher, release, sha256 }
            }
            "collect" => bench(bench::Action::CollectAll),
            "log-on" => bench(bench::Action::LogOn),
            "system-log" => bench(bench::Action::FetchSystemLog),
            "remove" => bench(bench::Action::RemoveAll),
            "restart" => bench(bench::Action::RestartIdrive),
            _ => panic!("unknown step {step}"),
        };
        commands.send(command).unwrap();
        assert!(
            until(&|event| match event {
                Event::InstallFinished(ok) | Event::UpdateFinished(ok) => Some(*ok),
                Event::BenchFinished { ok, .. } => Some(*ok),
                _ => None,
            }),
            "{step}"
        );
    }
    let _ = commands.send(Command::Disconnect);
}
