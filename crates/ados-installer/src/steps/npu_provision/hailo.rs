//! A Hailo accelerator on a Raspberry Pi 5 (an AI HAT): its driver and runtime,
//! the Python binding the sidecar imports, and a detector compiled for the chip.
//!
//! Everything but the fallback binding comes from the Raspberry Pi OS package
//! archive, which keeps driver, firmware, runtime and binding on one version.
//! Any other image has no such packages, and the caller then provisions the
//! detector that runs on the CPU.

use std::path::Path;

use ados_config::store::{section_path, update_config};
use ados_term::exec;
use ados_term::progress::ProgressSink;
use ados_vision_models::{active_detector, enable_vision, models_dir_at};
use serde_norway::Value as Yaml;

use super::coco::COCO_CLASSES;
use crate::steps::deps::apt_install;
use crate::steps::venv_agent::{venv_pip, venv_python};

/// Hailo's PCI vendor id, as sysfs prints it.
const VENDOR: &str = "0x1e60";

/// Where the packages put the compiled models.
const MODELS_DIR: &str = "/usr/share/hailo-models";

/// The chip families, which need runtimes that cannot be installed together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Chip {
    /// Hailo-8 and Hailo-8L, one PCI device id between them.
    Hailo8,
    Hailo10h,
}

impl Chip {
    /// The package that pulls in the driver, runtime, binding and models.
    fn package(self) -> &'static str {
        match self {
            Chip::Hailo8 => "hailo-all",
            Chip::Hailo10h => "hailo-h10-all",
        }
    }

    /// The package whose version is the runtime's.
    fn runtime_package(self) -> &'static str {
        match self {
            Chip::Hailo8 => "hailort",
            Chip::Hailo10h => "h10-hailort",
        }
    }

    /// The compiled detector for this chip, given what `hailortcli fw-control
    /// identify` printed. The 8L file also runs on a Hailo-8, slower, and the
    /// Hailo-8 file does not run on an 8L, so a chip that cannot be asked gets
    /// the 8L one.
    fn model(self, identity: &str) -> &'static str {
        match self {
            Chip::Hailo10h => "yolov8m_h10",
            Chip::Hailo8 if architecture(identity) == Some("HAILO8") => "yolov8s_h8",
            Chip::Hailo8 => "yolov8s_h8l",
        }
    }
}

/// The `Device Architecture` an `identify` report names.
fn architecture(identity: &str) -> Option<&str> {
    identity
        .lines()
        .find_map(|l| l.trim().strip_prefix("Device Architecture:"))
        .map(str::trim)
}

/// The Hailo accelerator on the PCI bus at `devices` (`/sys/bus/pci/devices`).
/// `Err` names a Hailo device no runtime package is known for.
pub(super) fn detect(devices: &Path) -> Result<Option<Chip>, String> {
    let attr = |dir: &Path, name: &str| {
        std::fs::read_to_string(dir.join(name))
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default()
    };
    let Some(dir) = std::fs::read_dir(devices)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .find(|dir| attr(dir, "vendor") == VENDOR)
    else {
        return Ok(None);
    };
    match attr(&dir, "device").as_str() {
        "0x2864" => Ok(Some(Chip::Hailo8)),
        "0x45c4" => Ok(Some(Chip::Hailo10h)),
        other => Err(format!(
            "the AI accelerator (Hailo device {other}) has no known runtime package"
        )),
    }
}

/// Install everything the accelerator needs and point the config at it. An
/// error is one plain sentence, and leaves the config as it was.
pub(super) fn provision(config: &Path, chip: Chip, sink: &ProgressSink) -> Result<(), String> {
    let package = chip.package();
    apt_install(&["dkms", package], true, sink).map_err(|e| {
        tracing::warn!(error = %e, package, "accelerator packages not installed");
        format!("the AI accelerator needs {package}, which only Raspberry Pi OS carries, and it could not be installed")
    })?;
    ensure_binding(chip, sink)?;
    ensure_driver()?;

    let identity = exec::run("hailortcli", &["fw-control", "identify"]).stdout;
    configure(config, Path::new(MODELS_DIR), chip.model(&identity))
}

/// Make `hailo_platform` import in the agent's Python. The venv sees the system
/// packages, so the packaged binding serves whenever the venv runs the system's
/// Python version; otherwise the binding is built for the venv's, from the
/// runtime's own source at the installed version.
fn ensure_binding(chip: Chip, sink: &ProgressSink) -> Result<(), String> {
    let imports = || exec::run_ok(&venv_python(), &["-c", "import numpy, hailo_platform"]);
    if imports() {
        return Ok(());
    }
    let shown = exec::run(
        "dpkg-query",
        &["-W", "-f", "${Version}", chip.runtime_package()],
    );
    let Some(source) = binding_source(&shown.stdout) else {
        return Err("the AI accelerator's runtime version could not be read".to_string());
    };
    sink.activity(
        "npu_provision",
        "building the AI accelerator's Python binding".to_string(),
    );
    let _ = apt_install(&["cmake"], false, sink);
    // The source pins `numpy<2`, which the agent does not use, though the
    // binding runs with either: its other needs are installed by name.
    let steps: [&[&str]; 2] = [
        &[
            "install",
            "--quiet",
            "wheel",
            "setuptools",
            "argcomplete",
            "contextlib2",
            "future",
            "netaddr",
            "netifaces",
            "numpy",
        ],
        &[
            "install",
            "--quiet",
            "--no-deps",
            "--no-build-isolation",
            &source,
        ],
    ];
    for args in steps {
        let res = exec::run(&venv_pip(), args);
        if !res.success() {
            tracing::warn!(stderr = %res.stderr.trim(), "building the accelerator binding failed");
            break;
        }
    }
    if imports() {
        Ok(())
    } else {
        Err("the AI accelerator's Python binding does not load in the agent's Python".to_string())
    }
}

/// The pip source of the binding for a runtime package `version` (`4.23.0`,
/// `4.20.0-1`). `None` for anything that is not a version.
fn binding_source(version: &str) -> Option<String> {
    let upstream = version.trim().split(['-', '+']).next()?;
    let numeric = upstream.split('.').count() == 3
        && upstream
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()));
    numeric.then(|| {
        format!(
            "git+https://github.com/hailo-ai/hailort@v{upstream}\
             #subdirectory=hailort/libhailort/bindings/python/platform"
        )
    })
}

/// Load the driver, or ask for the reboot that will.
fn ensure_driver() -> Result<(), String> {
    if ados_config::vision::hailo_present() {
        return Ok(());
    }
    let _ = exec::run("modprobe", &["hailo_pci"]);
    if ados_config::vision::hailo_present() {
        return Ok(());
    }
    if !exec::run_ok("modinfo", &["hailo_pci"]) {
        return Err(
            "the AI accelerator's driver did not build for this kernel; install the kernel \
             headers and run the installer again"
                .to_string(),
        );
    }
    crate::steps::reboot::signal_required("AI accelerator driver");
    Ok(())
}

/// Copy `model` from the packages' `source` directory into the models directory
/// and make it the detector, unless the config already names one.
fn configure(config: &Path, source: &Path, model: &str) -> Result<(), String> {
    if let Some(id) = active_detector(config) {
        tracing::info!(model = %id, "a detector is already configured; leaving it");
        return super::enable_vision_config(config, None, "auto").map(|_| ());
    }
    let file = format!("{model}.hef");
    let models = models_dir_at(config);
    let dest = models.join(&file);
    std::fs::create_dir_all(&models)
        .and_then(|()| std::fs::copy(source.join(&file), &dest))
        .map_err(|e| format!("the AI accelerator's detector {file} could not be placed: {e}"))?;
    update_config(config, |root| {
        let detector = section_path(root, &["vision", "detector"]);
        detector.insert("model_id".into(), model.into());
        detector.insert(
            "model_path".into(),
            dest.to_string_lossy().into_owned().into(),
        );
        detector.insert("head".into(), "yolo8".into());
        detector.insert("input_width".into(), 640.into());
        detector.insert("input_height".into(), 640.into());
        detector.insert(
            "class_labels".into(),
            Yaml::Sequence(COCO_CLASSES.iter().map(|c| Yaml::from(*c)).collect()),
        );
        section_path(root, &["vision"]).insert("backend".into(), "hailo".into());
        enable_vision(root);
        Ok(())
    })
    .map_err(|e| format!("writing the detector config failed: {e}"))?;
    tracing::info!(model, "the AI accelerator's detector is configured");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sysfs PCI bus holding `(address, vendor, device)` entries.
    #[cfg(unix)]
    fn bus(devices: &[(&str, &str, &str)]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for (address, vendor, device) in devices {
            let dir = root.path().join(address);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("vendor"), format!("{vendor}\n")).unwrap();
            std::fs::write(dir.join("device"), format!("{device}\n")).unwrap();
        }
        root
    }

    #[cfg(unix)]
    #[test]
    fn the_accelerator_is_found_by_its_pci_vendor() {
        let bridge = ("0001:00:00.0", "0x14e4", "0x2712");
        let found = |devices: &[(&str, &str, &str)]| detect(bus(devices).path());
        assert_eq!(found(&[bridge]), Ok(None));
        assert_eq!(
            found(&[bridge, ("0001:01:00.0", "0x1e60", "0x2864")]),
            Ok(Some(Chip::Hailo8))
        );
        assert_eq!(
            found(&[("0001:01:00.0", "0x1e60", "0x45c4")]),
            Ok(Some(Chip::Hailo10h))
        );
        let why = found(&[("0001:01:00.0", "0x1e60", "0x43a2")]).unwrap_err();
        assert!(why.contains("0x43a2"), "{why}");
        assert_eq!(detect(Path::new("/nonexistent/pci")), Ok(None));
    }

    #[test]
    fn the_model_matches_the_chip_and_an_unknown_one_gets_the_file_both_run() {
        let report = |arch: &str| {
            format!("Executing on device: 0001:01:00.0\nBoard Name: Hailo-8\nDevice Architecture: {arch}\n")
        };
        assert_eq!(Chip::Hailo8.model(&report("HAILO8")), "yolov8s_h8");
        assert_eq!(Chip::Hailo8.model(&report("HAILO8L")), "yolov8s_h8l");
        assert_eq!(Chip::Hailo8.model(""), "yolov8s_h8l");
        assert_eq!(Chip::Hailo10h.model(""), "yolov8m_h10");
    }

    #[test]
    fn the_binding_is_built_from_the_installed_runtimes_version() {
        for version in ["4.23.0", "4.20.0-1", "4.20.0+1\n"] {
            let source = binding_source(version).unwrap();
            assert!(source.contains("hailort@v4.2"), "{source}");
            assert!(
                !source.contains("0-1") && !source.contains('\n'),
                "{source}"
            );
        }
        for bad in ["", "unknown", "4.23", "4.x.0"] {
            assert_eq!(binding_source(bad), None, "{bad:?}");
        }
    }

    fn node(vision: &str) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.yaml");
        let models = dir.path().join("models");
        std::fs::write(
            &config,
            format!("vision:\n  models_dir: '{}'\n{vision}", models.display()),
        )
        .unwrap();
        let source = dir.path().join("packaged");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("yolov8s_h8l.hef"), "hef").unwrap();
        (dir, config, source)
    }

    fn read(config: &Path) -> Yaml {
        serde_norway::from_str(&std::fs::read_to_string(config).unwrap()).unwrap()
    }

    #[test]
    fn the_detector_is_placed_and_named_with_its_classes() {
        let (dir, config, source) = node("");
        configure(&config, &source, "yolov8s_h8l").unwrap();
        let doc = read(&config);
        let vision = &doc["vision"];
        assert_eq!(vision["enabled"], Yaml::from(true));
        assert_eq!(vision["backend"], Yaml::from("hailo"));
        let detector = &vision["detector"];
        let placed = dir.path().join("models").join("yolov8s_h8l.hef");
        assert!(placed.is_file());
        assert_eq!(detector["model_path"].as_str(), placed.to_str());
        let labels = detector["class_labels"].as_sequence().unwrap();
        assert_eq!(labels.len(), 80);
        assert_eq!(labels[0], Yaml::from("person"));
        assert_eq!(labels[79], Yaml::from("toothbrush"));
    }

    #[test]
    fn an_operators_detector_stays() {
        let (_dir, config, source) =
            node("  backend: onnx\n  detector:\n    model_id: mine\n    model_path: /m.onnx\n");
        configure(&config, &source, "yolov8s_h8l").unwrap();
        let vision = &read(&config)["vision"];
        assert_eq!(vision["backend"], Yaml::from("onnx"));
        assert_eq!(vision["detector"]["model_id"], Yaml::from("mine"));
    }

    #[test]
    fn a_missing_model_leaves_the_config_alone() {
        let (_dir, config, source) = node("");
        let before = std::fs::read_to_string(&config).unwrap();
        assert!(configure(&config, &source, "yolov8s_h8").is_err());
        assert_eq!(std::fs::read_to_string(&config).unwrap(), before);
    }
}
