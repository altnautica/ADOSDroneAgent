//! The systemd unit snapshot one install run takes before the systemd step, and
//! its restore.
//!
//! The systemd step rewrites the shipped unit files, prunes retired ones, edits
//! their drop-ins and changes enable links. Restoring the old binaries alone
//! would leave them under the new units: an older supervisor relies on enable
//! links the new units no longer declare, so after a reboot the units it never
//! starts itself would stay down. The snapshot covers every unit name the run
//! may touch (the shipped set and the retired set): the file, its `.d` drop-in
//! directory and every `*.wants/` link to it. Runtime plugin units are outside
//! that set and are never touched.

use std::io;
use std::path::{Path, PathBuf};

use super::transaction::copy_durable;
use crate::{env, fault};

/// The unit names a run may touch: the units shipped in `shipped` (the new
/// release's unit dir) and the retired set it prunes.
pub fn scope(shipped: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(shipped)
        .map(|read| {
            read.flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| crate::cycle::is_agent_unit(n))
                .collect()
        })
        .unwrap_or_default();
    names.extend(ados_protocol::units::RETIRED.iter().map(|n| n.to_string()));
    names.sort();
    names.dedup();
    names
}

/// The unit names a snapshot covers, one per line.
const SCOPE: &str = "scope";
/// The saved unit files.
const FILES: &str = "files";
/// The saved drop-in directories.
const DROPINS: &str = "dropins";
/// The saved enable links: `<wants dir>/<unit>\t<target>` per line.
const LINKS: &str = "links";

/// The `*.wants` directories directly under `systemd_dir`.
fn wants_dirs(systemd_dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(systemd_dir) else {
        return Vec::new();
    };
    read.flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".wants"))
        })
        .collect()
}

/// Save the state of every unit in `names` under `systemd_dir` into `dest`,
/// replacing whatever an earlier run left there.
pub fn snapshot_units(systemd_dir: &Path, names: &[String], dest: &Path) -> io::Result<()> {
    if dest.exists() {
        std::fs::remove_dir_all(dest)?;
    }
    std::fs::create_dir_all(dest.join(FILES))?;
    std::fs::create_dir_all(dest.join(DROPINS))?;
    let mut links = String::new();
    for name in names {
        let unit = systemd_dir.join(name);
        // A masked unit is a link to /dev/null, kept as a link.
        if let Ok(target) = std::fs::read_link(&unit) {
            links.push_str(&format!("{name}\t{}\n", target.display()));
        } else if unit.is_file() {
            copy_durable(&unit, &dest.join(FILES).join(name))?;
        }
        let dropin = systemd_dir.join(format!("{name}.d"));
        if dropin.is_dir() {
            let saved = dest.join(DROPINS).join(format!("{name}.d"));
            std::fs::create_dir_all(&saved)?;
            for entry in std::fs::read_dir(&dropin)?.flatten() {
                if entry.path().is_file() {
                    copy_durable(&entry.path(), &saved.join(entry.file_name()))?;
                }
            }
        }
    }
    for dir in wants_dirs(systemd_dir) {
        let wants = dir.file_name().unwrap_or_default().to_string_lossy();
        for name in names {
            let link = dir.join(name);
            if let Ok(target) = std::fs::read_link(&link) {
                links.push_str(&format!("{wants}/{name}\t{}\n", target.display()));
            }
        }
    }
    env::write_atomic_durable(&dest.join(LINKS), links.as_bytes(), None)?;
    env::write_atomic_durable(
        &dest.join(SCOPE),
        (names.join("\n") + "\n").as_bytes(),
        None,
    )
}

/// The units in the snapshot's scope that did not exist when it was taken. One
/// of them still running belongs to the build being rolled back.
pub fn absent_units(snapshot: &Path) -> io::Result<Vec<String>> {
    let scope = std::fs::read_to_string(snapshot.join(SCOPE))?;
    let links = std::fs::read_to_string(snapshot.join(LINKS))?;
    let linked = |name: &str| links.lines().any(|l| l.split('\t').next() == Some(name));
    Ok(scope
        .lines()
        .filter(|name| !name.is_empty())
        .filter(|name| !snapshot.join(FILES).join(name).is_file() && !linked(name))
        .map(str::to_string)
        .collect())
}

/// Put `systemd_dir` back to the state `snapshot` recorded for its units: each
/// unit file and drop-in directory as it was (removed when it did not exist),
/// and exactly the enable links it had. Safe to run again after a run that was
/// killed part-way. The caller reloads systemd.
pub fn restore_units(systemd_dir: &Path, snapshot: &Path) -> io::Result<()> {
    let scope = std::fs::read_to_string(snapshot.join(SCOPE))?;
    let names: Vec<&str> = scope.lines().filter(|l| !l.is_empty()).collect();
    for name in &names {
        fault::point();
        let saved = snapshot.join(FILES).join(name);
        let unit = systemd_dir.join(name);
        if saved.is_file() {
            env::write_atomic_durable(&unit, &std::fs::read(&saved)?, Some(0o644))?;
        } else if unit.symlink_metadata().is_ok() {
            std::fs::remove_file(&unit)?;
        }
        let dropin = systemd_dir.join(format!("{name}.d"));
        if dropin.exists() {
            std::fs::remove_dir_all(&dropin)?;
        }
        let saved_dropin = snapshot.join(DROPINS).join(format!("{name}.d"));
        if saved_dropin.is_dir() {
            std::fs::create_dir_all(&dropin)?;
            for entry in std::fs::read_dir(&saved_dropin)?.flatten() {
                std::fs::copy(entry.path(), dropin.join(entry.file_name()))?;
            }
        }
        for dir in wants_dirs(systemd_dir) {
            let link = dir.join(name);
            if link.symlink_metadata().is_ok() {
                std::fs::remove_file(&link)?;
            }
        }
    }
    let links = std::fs::read_to_string(snapshot.join(LINKS))?;
    for line in links.lines() {
        let Some((rel, target)) = line.split_once('\t') else {
            continue;
        };
        let link = systemd_dir.join(rel);
        fault::point();
        if let Some(parent) = link.parent() {
            std::fs::create_dir_all(parent)?;
        }
        symlink(Path::new(target), &link)?;
    }
    Ok(())
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn symlink(_target: &Path, _link: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    #[test]
    fn a_restore_puts_back_the_units_drop_ins_and_links_a_run_changed() {
        let tmp = tempfile::tempdir().unwrap();
        let etc = tmp.path().join("etc");
        let snap = tmp.path().join("snap");
        let wants = etc.join("ados-supervisor.service.wants");
        std::fs::create_dir_all(&wants).unwrap();
        std::fs::create_dir_all(etc.join("ados-control.service.d")).unwrap();
        let old =
            "[Unit]\nPartOf=ados-supervisor.service\n[Install]\nWantedBy=ados-supervisor.service\n";
        std::fs::write(etc.join("ados-control.service"), old).unwrap();
        std::fs::write(etc.join("ados-control.service.d/front.conf"), "old\n").unwrap();
        std::os::unix::fs::symlink(
            etc.join("ados-control.service"),
            wants.join("ados-control.service"),
        )
        .unwrap();
        // A plugin unit outside the scope.
        std::os::unix::fs::symlink(
            etc.join("ados-plugin-x.service"),
            wants.join("ados-plugin-x.service"),
        )
        .unwrap();
        let names = vec![
            "ados-control.service".to_string(),
            "ados-new.service".to_string(),
        ];
        snapshot_units(&etc, &names, &snap).unwrap();

        // The run: new unit body with no [Install], link dropped, drop-in
        // rewritten, a new unit shipped.
        std::fs::write(etc.join("ados-control.service"), "[Unit]\n").unwrap();
        std::fs::remove_file(wants.join("ados-control.service")).unwrap();
        std::fs::write(etc.join("ados-control.service.d/front.conf"), "new\n").unwrap();
        std::fs::write(etc.join("ados-new.service"), "[Unit]\n").unwrap();
        std::os::unix::fs::symlink(etc.join("ados-new.service"), wants.join("ados-new.service"))
            .unwrap();

        assert_eq!(absent_units(&snap).unwrap(), ["ados-new.service"]);
        restore_units(&etc, &snap).unwrap();

        assert_eq!(
            std::fs::read_to_string(etc.join("ados-control.service")).unwrap(),
            old
        );
        assert_eq!(
            std::fs::read_to_string(etc.join("ados-control.service.d/front.conf")).unwrap(),
            "old\n"
        );
        assert_eq!(
            std::fs::read_link(wants.join("ados-control.service")).unwrap(),
            etc.join("ados-control.service")
        );
        assert!(!etc.join("ados-new.service").exists());
        assert!(wants.join("ados-new.service").symlink_metadata().is_err());
        assert!(wants
            .join("ados-plugin-x.service")
            .symlink_metadata()
            .is_ok());
    }

    /// The scope is the shipped set, with the target and slice, and the retired
    /// set; a runtime plugin unit is in neither.
    #[test]
    fn the_scope_is_what_the_release_ships_or_retires() {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["ados-video.service", "ados.target", "README", "x.service"] {
            std::fs::write(tmp.path().join(name), "").unwrap();
        }
        let names = scope(tmp.path());
        for name in ["ados-video.service", "ados.target"] {
            assert!(names.iter().any(|n| n == name), "{name}");
        }
        for name in ados_protocol::units::RETIRED {
            assert!(names.iter().any(|n| n == name), "{name}");
        }
        assert_eq!(names.len(), 2 + ados_protocol::units::RETIRED.len());
    }
}
