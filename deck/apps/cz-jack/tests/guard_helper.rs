//! Runs `helper/cz-jack-guard` without root, on mock tools and its own state,
//! sysfs and procfs folders.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Env {
    root: PathBuf,
    bin: PathBuf,
    state: PathBuf,
    sys: PathBuf,
    proc_v6: PathBuf,
    log: PathBuf,
    mac_file: PathBuf,
    ip4_file: PathBuf,
    gw4_file: PathBuf,
    helper: PathBuf,
}

impl Env {
    fn new(tag: &str, with_dhclient: bool, managed: bool) -> Self {
        let root = std::env::temp_dir().join(format!("cz-jack-guard-ut-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let bin = root.join("bin");
        let state = root.join("state");
        let sys = root.join("sys");
        let proc_v6 = root.join("proc_v6");
        let if_sys = sys.join("eth0");
        let if_v6 = proc_v6.join("eth0");
        for d in [&bin, &state, &if_sys, &if_v6] {
            fs::create_dir_all(d).unwrap();
        }
        let log = root.join("commands.log");
        let mac_file = root.join("cur_mac");
        let ip4_file = root.join("cur_ip4");
        let gw4_file = root.join("cur_gw4");
        let flags_file = root.join("cur_flags");
        let nm_file = root.join("cur_nm");

        fs::write(&log, "").unwrap();
        fs::write(&mac_file, "b8:27:eb:11:22:33\n").unwrap();
        fs::write(if_sys.join("address"), "b8:27:eb:11:22:33\n").unwrap();
        fs::write(if_v6.join("disable_ipv6"), "0\n").unwrap();
        fs::write(&ip4_file, "192.168.1.50/24 dynamic\n").unwrap();
        fs::write(&gw4_file, "192.168.1.1\n").unwrap();
        fs::write(&flags_file, "BROADCAST,MULTICAST,UP,LOWER_UP\n").unwrap();
        fs::write(&nm_file, if managed { "connected\n" } else { "unmanaged\n" }).unwrap();

        let write_mock = |name: &str, body: &str| {
            let p = bin.join(name);
            fs::write(&p, body).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        };

        write_mock(
            "ip",
            &format!(
                r#"#!/bin/sh
set -eu
echo "ip $*" >> "{log}"
case "$*" in
  "-d link show dev eth0")
    mac=$(cat "{mac}")
    flags=$(cat "{flags}")
    echo "2: eth0: <$flags> mtu 1500 state UP"
    echo "    link/ether $mac brd ff:ff:ff:ff:ff:ff permaddr b8:27:eb:11:22:33"
    ;;
  "-o link show dev eth0")
    mac=$(cat "{mac}")
    flags=$(cat "{flags}")
    echo "2: eth0: <$flags> mtu 1500 state UP\\    link/ether $mac brd ff:ff:ff:ff:ff:ff"
    ;;
  "-4 -o addr show dev eth0")
    if [ -s "{ip4}" ]; then
      while IFS= read -r line; do
        [ -n "$line" ] || continue
        echo "2: eth0    inet $line scope global eth0"
      done < "{ip4}"
    fi
    ;;
  "-6 -o addr show dev eth0 scope global")
    echo "2: eth0    inet6 fd00::10/64 scope global"
    ;;
  "-4 route show default dev eth0")
    if [ -s "{gw4}" ]; then
      gw=$(cat "{gw4}")
      echo "default via $gw dev eth0"
    fi
    ;;
  "link set dev eth0 address "*)
    new_mac=$(echo "$*" | awk '{{print $NF}}')
    echo "$new_mac" > "{mac}"
    echo "$new_mac" > "{sys_addr}"
    ;;
  "-4 addr flush dev eth0")
    : > "{ip4}"
    : > "{gw4}"
    ;;
  "-4 addr replace "*)
    cidr=$4
    echo "$cidr static" >> "{ip4}"
    ;;
  "-4 route replace default via "*)
    gw=$6
    echo "$gw" > "{gw4}"
    ;;
  *)
    ;;
esac
"#,
                log = log.display(),
                mac = mac_file.display(),
                flags = flags_file.display(),
                ip4 = ip4_file.display(),
                gw4 = gw4_file.display(),
                sys_addr = if_sys.join("address").display(),
            ),
        );

        write_mock(
            "nmcli",
            &format!(
                r#"#!/bin/sh
set -eu
echo "nmcli $*" >> "{log}"
case "$*" in
  "-t -f DEVICE,STATE device")
    st=$(cat "{nm}")
    echo "eth0:$st"
    ;;
  "device set eth0 managed no")
    echo "unmanaged" > "{nm}"
    ;;
  "device set eth0 managed yes")
    echo "connected" > "{nm}"
    ;;
esac
"#,
                log = log.display(),
                nm = nm_file.display(),
            ),
        );

        write_mock(
            "ethtool",
            r#"#!/bin/sh
echo "Permanent address: b8:27:eb:11:22:33"
"#,
        );

        if with_dhclient {
            write_mock(
                "dhclient",
                &format!(
                    r#"#!/bin/sh
set -eu
echo "dhclient $*" >> "{log}"
echo "10.0.30.77/24 dynamic" > "{ip4}"
echo "10.0.30.1" > "{gw4}"
"#,
                    log = log.display(),
                    ip4 = ip4_file.display(),
                    gw4 = gw4_file.display(),
                ),
            );
        }

        write_mock(
            "dhcpcd",
            &format!(
                r#"#!/bin/sh
set -eu
echo "dhcpcd $*" >> "{log}"
case "$*" in
  "-x "*) exit 0 ;;
  *)
    echo "10.0.40.88/24 dynamic" > "{ip4}"
    echo "10.0.40.1" > "{gw4}"
    ;;
esac
"#,
                log = log.display(),
                ip4 = ip4_file.display(),
                gw4 = gw4_file.display(),
            ),
        );

        write_mock(
            "timeout",
            r#"#!/bin/sh
shift
exec "$@"
"#,
        );
        write_mock("pkill", "#!/bin/sh\nexit 0\n");
        write_mock("pgrep", "#!/bin/sh\nexit 1\n");
        write_mock("unshare", "#!/bin/sh\nexit 1\n");

        let helper = Path::new(env!("CARGO_MANIFEST_DIR")).join("helper/cz-jack-guard");
        Self { root, bin, state, sys, proc_v6, log, mac_file, ip4_file, gw4_file, helper }
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        let path = format!("{}:/usr/bin:/bin", self.bin.display());
        Command::new("sh")
            .arg(&self.helper)
            .args(args)
            .env("CZ_JACK_GUARD_PATH", path)
            .env("CZ_JACK_GUARD_STATE", &self.state)
            .env("CZ_JACK_GUARD_SYS", &self.sys)
            .env("CZ_JACK_GUARD_PROC_V6", &self.proc_v6)
            .output()
            .unwrap()
    }

    fn commands(&self) -> String {
        fs::read_to_string(&self.log).unwrap()
    }

    fn clear_log(&self) {
        fs::write(&self.log, "").unwrap();
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn guard_rejects_var_tmp_state_dir() {
    let helper = Path::new(env!("CARGO_MANIFEST_DIR")).join("helper/cz-jack-guard");
    let out = Command::new("sh")
        .arg(&helper)
        .args(["on", "eth0"])
        .env("CZ_JACK_GUARD_STATE", "/var/tmp/cz-jack-guard-test")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn guard_quiesce_clone_restore_and_idempotent_off_with_dhclient() {
    let env = Env::new("dhc", true, true);

    let on = env.run(&["on", "eth0"]);
    assert!(on.status.success(), "stderr={}", String::from_utf8_lossy(&on.stderr));
    let on_out = String::from_utf8_lossy(&on.stdout);
    assert!(on_out.contains("guarded"), "{on_out}");
    assert!(on_out.contains("permaddr=b8:27:eb:11:22:33"), "{on_out}");

    let snap = env.state.join("eth0");
    let mode = fs::metadata(&snap).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "snapshot must be 0600");
    let snap_txt = fs::read_to_string(&snap).unwrap();
    for want in [
        "permaddr=b8:27:eb:11:22:33",
        "old_arp=on",
        "old_up=yes",
        "old_v6=0",
        "old_managed=yes",
        "old_gw4=192.168.1.1",
        "old_ip4=192.168.1.50/24|dynamic",
    ] {
        assert!(snap_txt.contains(want), "missing {want} in {snap_txt}");
    }
    assert_eq!(fs::read_to_string(env.proc_v6.join("eth0/disable_ipv6")).unwrap().trim(), "1");
    let cmds = env.commands();
    assert!(cmds.contains("ip link set dev eth0 arp off"), "{cmds}");
    assert!(cmds.contains("nmcli device set eth0 managed no"), "{cmds}");
    assert!(cmds.contains("ip -4 addr flush dev eth0"), "{cmds}");
    assert!(cmds.contains("ip -6 addr flush dev eth0"), "{cmds}");
    assert!(cmds.contains("ip neigh flush dev eth0"), "{cmds}");

    assert_eq!(env.run(&["clone", "eth0", "01:80:c2:00:00:0e"]).status.code(), Some(2));
    assert_eq!(env.run(&["clone", "eth0", "ff:ff:ff:ff:ff:ff"]).status.code(), Some(2));

    env.clear_log();
    let cl = env.run(&["clone", "eth0", "00:50:56:AA:30:07"]);
    assert!(cl.status.success(), "stderr={}", String::from_utf8_lossy(&cl.stderr));
    let cl_out = String::from_utf8_lossy(&cl.stdout);
    assert_eq!(cl_out.trim(), "10.0.30.77\ncidr=10.0.30.77/24\ngw=10.0.30.1");
    let cmds = env.commands();
    let p_down = cmds.find("ip link set dev eth0 down").expect(&cmds);
    let p_addr = cmds.find("ip link set dev eth0 address 00:50:56:aa:30:07").expect(&cmds);
    let p_arp = cmds.find("ip link set dev eth0 arp on").expect(&cmds);
    let p_up = cmds.find("ip link set dev eth0 up").expect(&cmds);
    let p_dhc = cmds.find("dhclient -1 -4 -cf /dev/null").expect(&cmds);
    assert!(p_down < p_addr && p_addr < p_arp && p_arp < p_up && p_up < p_dhc, "{cmds}");
    assert!(!cmds.contains(" -H ") && !cmds.contains(" -h ") && !cmds.contains("--hostname"), "{cmds}");

    env.clear_log();
    let rs = env.run(&["restore", "eth0"]);
    assert!(rs.status.success(), "stderr={}", String::from_utf8_lossy(&rs.stderr));
    assert_eq!(fs::read_to_string(&env.mac_file).unwrap().trim(), "b8:27:eb:11:22:33");
    assert!(env.commands().contains("ip link set dev eth0 arp off up"));
    assert!(snap.exists(), "snapshot stays until off");

    env.clear_log();
    let off = env.run(&["off", "eth0"]);
    assert!(off.status.success(), "stderr={}", String::from_utf8_lossy(&off.stderr));
    assert_eq!(String::from_utf8_lossy(&off.stdout).trim(), "restored");
    assert!(!snap.exists());
    assert_eq!(fs::read_to_string(env.proc_v6.join("eth0/disable_ipv6")).unwrap().trim(), "0");
    assert!(env.commands().contains("ip link set dev eth0 arp on"));

    let off2 = env.run(&["off", "eth0"]);
    assert!(off2.status.success());
    assert_eq!(String::from_utf8_lossy(&off2.stdout).trim(), "not guarded");
}

#[test]
fn guard_dhcpcd_fallback_omits_hostname_and_restores_static_ip() {
    let env = Env::new("dhcpcd", false, false);
    assert!(env.run(&["on", "eth0"]).status.success());
    env.clear_log();
    let cl = env.run(&["clone", "eth0", "3c:22:fb:11:22:33"]);
    assert!(cl.status.success(), "stderr={}", String::from_utf8_lossy(&cl.stderr));
    let out = String::from_utf8_lossy(&cl.stdout);
    assert_eq!(out.trim(), "10.0.40.88\ncidr=10.0.40.88/24\ngw=10.0.40.1");
    let cmds = env.commands();
    assert!(cmds.contains("dhcpcd -1 -4 -t 20 -f /dev/null -F disable eth0"), "{cmds}");
    assert!(!cmds.contains(" -h ") && !cmds.contains("--hostname") && !cmds.contains(" -H "), "{cmds}");

    assert!(env.run(&["off", "eth0"]).status.success());
    assert_eq!(fs::read_to_string(&env.mac_file).unwrap().trim(), "b8:27:eb:11:22:33");
    assert!(fs::read_to_string(&env.ip4_file).unwrap().contains("192.168.1.50/24"));
    assert_eq!(fs::read_to_string(&env.gw4_file).unwrap().trim(), "192.168.1.1");
}
