//! Exercise the shipped Rack CLI across native VirtIO ext4 boots.
use std::{
    fs,
    process::{self, Command},
    thread,
    time::Duration,
};

fn rack(args: &[&str]) -> String {
    let result = Command::new("/bin/rack")
        .args(["--trust", "/data/trust.json"])
        .args(args)
        .env("HOME", "/root")
        .stdin(process::Stdio::inherit())
        .output()
        .expect("start Rack");
    assert!(
        result.status.success(),
        "rack {args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).expect("Rack output is UTF-8")
}

fn installed(version: &str) {
    assert!(rack(&["list"]).contains(&format!("rack-fixture {version}-r0")));
    rack(&["verify", "rack-fixture"]);
    assert_eq!(rack(&["run", "rack-fixture"]).trim(), version);
}

fn verify_full_disk() {
    installed("2.0.0");
    let result = Command::new("/bin/rack")
        .args(["remove", "rack-fixture"])
        .stdin(process::Stdio::inherit())
        .output()
        .expect("start Rack with a full disk");
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("additional bytes"), "{error}");
    installed("2.0.0");
    fs::remove_file("/data/fill").unwrap();
    fs::File::open("/data").unwrap().sync_all().unwrap();
    rack(&["remove", "rack-fixture"]);
    rack(&["rollback"]);
    installed("2.0.0");
    assert_eq!(fs::read("/root/keep.txt").unwrap(), b"retained data");
}

fn main() {
    let user_file = "/root/keep.txt";
    if fs::exists("/data/fill").expect("check if the disk was filled") {
        verify_full_disk();
        println!("RACK NATIVE LOW SPACE PASS");
    } else if fs::exists(user_file).expect("check retained user file") {
        assert_eq!(fs::read(user_file).unwrap(), b"retained data");
        installed("2.0.0");
        rack(&["remove", "rack-fixture"]);
        assert!(!rack(&["list"]).contains("rack-fixture"));
        rack(&["rollback"]);
        installed("2.0.0");
        assert_eq!(fs::read(user_file).unwrap(), b"retained data");
        println!("RACK NATIVE REBOOT PASS");
    } else {
        rack(&["import", "/data/packages-v1.tar"]);
        rack(&["install", "rack-fixture"]);
        installed("1.0.0");
        rack(&["import", "/data/packages-v2.tar"]);
        rack(&["upgrade", "rack-fixture"]);
        installed("2.0.0");
        fs::write(user_file, b"retained data").unwrap();
        fs::File::open(user_file).unwrap().sync_all().unwrap();
        fs::File::open("/root").unwrap().sync_all().unwrap();
        println!("RACK NATIVE FIRST BOOT PASS");
    }
    loop {
        thread::sleep(Duration::from_secs(1));
    }
}
