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

fn check_base_selection() {
    let api = fs::read_to_string("/etc/hatos/app-api").unwrap();
    let marker = "/root/new-base-active.txt";
    let active = "/var/lib/hatos/rack/active.json";
    assert_eq!(fs::read("/root/keep.txt").unwrap(), b"retained data");
    match (api.trim(), fs::exists(marker).unwrap()) {
        ("2", false) => {
            installed("2.0.0");
            rack(&["import", "/data/packages-v3.tar"]);
            rack(&["upgrade", "rack-fixture"]);
            installed("3.0.0");
            fs::write(marker, fs::read(active).unwrap()).unwrap();
            fs::File::open(marker).unwrap().sync_all().unwrap();
            fs::File::open("/root").unwrap().sync_all().unwrap();
            println!("RACK NATIVE NEW BASE PASS");
        }
        ("1", true) => {
            installed("2.0.0");
            assert!(rack(&["history"]).contains("incompatible"));
            assert_eq!(fs::read(active).unwrap(), fs::read(marker).unwrap());
            println!("RACK NATIVE BASE FALLBACK PASS");
        }
        ("2", true) => {
            installed("3.0.0");
            assert_eq!(fs::read(active).unwrap(), fs::read(marker).unwrap());
            println!("RACK NATIVE BASE RESTORED PASS");
        }
        _ => unreachable!("base compatibility smoke called in the normal CLI boot"),
    }
}

fn main() {
    let user_file = "/root/keep.txt";
    if fs::read_to_string("/etc/hatos/app-api").unwrap().trim() == "2"
        || fs::exists("/root/new-base-active.txt").unwrap()
    {
        check_base_selection();
    } else if fs::exists("/data/fill").expect("check if the disk was filled") {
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
        // Keep this save unsynced and give the default five-second journal
        // deadline time to elapse before the host stops the VM.
        thread::sleep(Duration::from_secs(7));
        println!("RACK NATIVE FIRST BOOT PASS");
    }
    loop {
        thread::sleep(Duration::from_secs(1));
    }
}
