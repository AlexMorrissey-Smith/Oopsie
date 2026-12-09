//! Listing the drives Oopsie can look at, with the names and kinds people recognise.
//!
//! Each platform asks its own tool (`diskutil` on macOS, `lsblk` on Linux, PowerShell's
//! `Get-Disk` on Windows) and turns the answer into [`Drive`]s. The parsing is plain functions
//! over the tools' output, so it is tested on every platform.

use crate::model::{Chance, Drive, DriveKind};
use serde::Deserialize;
use std::io;
use std::path::Path;

/// Lists whole drives: memory cards first, then USB drives, then the computer's own drives.
pub fn list() -> io::Result<Vec<Drive>> {
    #[cfg(target_os = "macos")]
    let mut drives = macos::list()?;
    #[cfg(target_os = "linux")]
    let mut drives = linux::list()?;
    #[cfg(windows)]
    let mut drives = windows::list()?;
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    let mut drives: Vec<Drive> = Vec::new();
    sort(&mut drives);
    Ok(drives)
}

/// A disk image file, as a drive.
pub fn from_image(path: &Path) -> io::Result<Drive> {
    let meta = std::fs::metadata(path)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Disk image".to_string());
    Ok(Drive {
        path: path.to_string_lossy().into_owned(),
        name,
        kind: DriveKind::DiskImage,
        size: meta.len(),
        format: None,
        mount_point: None,
        chance: Chance::Good,
        is_boot: false,
    })
}

/// Puts cards first, then USB drives, then images, then the computer's own drives.
pub fn sort(drives: &mut [Drive]) {
    drives.sort_by_key(|d| {
        let rank = match d.kind {
            DriveKind::MemoryCard => 0,
            DriveKind::UsbDrive => 1,
            DriveKind::DiskImage => 2,
            DriveKind::Other => 3,
            DriveKind::ThisComputer => 4,
        };
        (rank, d.is_boot, d.path.clone())
    });
}

/// Guesses whether a product name is a card reader.
fn looks_like_card(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    [
        "sd card",
        "sd/mmc",
        "sdxc",
        "sdhc",
        "card reader",
        "cfexpress",
        "compactflash",
        "cf card",
        "mmc",
        "multi-card",
        "multicard",
        "sd reader",
        "microsd",
        "xqd",
    ]
    .iter()
    .any(|k| m.contains(k))
}

/// The name to show when a drive has no label.
fn fallback_name(kind: DriveKind) -> &'static str {
    match kind {
        DriveKind::MemoryCard => "Memory card",
        DriveKind::UsbDrive => "USB drive",
        DriveKind::ThisComputer => "This computer",
        DriveKind::DiskImage => "Disk image",
        DriveKind::Other => "Drive",
    }
}

fn pick_name(label: Option<&str>, model: Option<&str>, kind: DriveKind) -> String {
    let clean = |s: &str| s.trim().to_string();
    match label
        .map(clean)
        .filter(|s| !s.is_empty() && s != "NO NAME" && s != "Untitled")
    {
        Some(l) => l,
        None => match (kind, model.map(clean).filter(|s| !s.is_empty())) {
            (DriveKind::MemoryCard, _) | (_, None) => fallback_name(kind).to_string(),
            (_, Some(m)) => m,
        },
    }
}

/// macOS `diskutil` output.
pub mod macos_parse {
    use super::*;

    /// `diskutil list -plist`.
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "PascalCase")]
    pub struct List {
        /// Every whole disk with its partitions.
        #[serde(default)]
        pub all_disks_and_partitions: Vec<WholeDisk>,
    }

    /// One whole disk in `diskutil list`.
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "PascalCase")]
    pub struct WholeDisk {
        /// `disk4`.
        pub device_identifier: String,
        /// Size in bytes.
        #[serde(default)]
        pub size: u64,
        /// Partitions, each maybe with a volume.
        #[serde(default)]
        pub partitions: Vec<Part>,
        /// Name when the whole disk holds one volume.
        #[serde(default)]
        pub volume_name: Option<String>,
        /// Mount point when the whole disk holds one volume.
        #[serde(default)]
        pub mount_point: Option<String>,
        /// Content type of the whole disk.
        #[serde(default)]
        pub content: Option<String>,
    }

    /// A partition in `diskutil list`.
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "PascalCase")]
    pub struct Part {
        /// Volume name.
        #[serde(default)]
        pub volume_name: Option<String>,
        /// Mount point.
        #[serde(default)]
        pub mount_point: Option<String>,
        /// Partition type, e.g. `DOS_FAT_32`, `Windows_NTFS`, `EFI`.
        #[serde(default)]
        pub content: Option<String>,
        /// Size in bytes.
        #[serde(default)]
        pub size: u64,
    }

    /// The fields of `diskutil info -plist diskN` that matter.
    #[derive(Debug, Default, Deserialize)]
    #[serde(rename_all = "PascalCase")]
    pub struct Info {
        /// `USB`, `Secure Digital`, `Apple Fabric`, `PCI-Express`, `Disk Image`.
        #[serde(default)]
        pub bus_protocol: Option<String>,
        /// True for the computer's own drives.
        #[serde(default)]
        pub internal: bool,
        /// True for removable media.
        #[serde(default)]
        pub removable_media: bool,
        /// True for SSDs.
        #[serde(default)]
        pub solid_state: bool,
        /// Product name.
        #[serde(default)]
        pub media_name: Option<String>,
        /// `Physical`, `Virtual` or `Unknown`.
        #[serde(default)]
        pub virtual_or_physical: Option<String>,
        /// Block size.
        #[serde(default)]
        pub device_block_size: Option<u32>,
    }

    /// Builds a drive from a disk's listing and info. Returns `None` for disks to hide (the
    /// virtual disks APFS makes on top of a real one).
    pub fn to_drive(disk: &WholeDisk, info: &Info, boot_disks: &[String]) -> Option<Drive> {
        let bus = info.bus_protocol.as_deref().unwrap_or("");
        if info.virtual_or_physical.as_deref() == Some("Virtual") && bus != "Disk Image" {
            return None;
        }
        if disk.content.as_deref() == Some("Apple_APFS_Container") {
            return None;
        }
        let model = info.media_name.as_deref().unwrap_or("");
        let kind = if bus == "Disk Image" {
            DriveKind::DiskImage
        } else if bus == "Secure Digital" || looks_like_card(model) {
            DriveKind::MemoryCard
        } else if info.internal {
            DriveKind::ThisComputer
        } else if bus == "USB" || bus == "Thunderbolt" || info.removable_media {
            DriveKind::UsbDrive
        } else {
            DriveKind::Other
        };
        // The largest named partition gives the label and format.
        let main = disk
            .partitions
            .iter()
            .filter(|p| p.content.as_deref() != Some("EFI"))
            .max_by_key(|p| p.size);
        let label = main
            .and_then(|p| p.volume_name.as_deref())
            .or(disk.volume_name.as_deref());
        let mount = main
            .and_then(|p| p.mount_point.clone())
            .or_else(|| disk.mount_point.clone());
        let format = main
            .and_then(|p| p.content.clone())
            .or_else(|| disk.content.clone());
        let is_boot = boot_disks.iter().any(|b| b == &disk.device_identifier);
        let chance = if kind == DriveKind::ThisComputer && info.solid_state {
            Chance::Low
        } else {
            Chance::Good
        };
        Some(Drive {
            path: format!("/dev/{}", disk.device_identifier),
            name: pick_name(label, Some(model), kind),
            kind,
            size: disk.size,
            format,
            mount_point: mount,
            chance,
            is_boot,
        })
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::macos_parse::*;
    use super::*;
    use std::process::Command;

    fn plist<T: serde::de::DeserializeOwned>(args: &[&str]) -> io::Result<T> {
        let out = Command::new("/usr/sbin/diskutil").args(args).output()?;
        if !out.status.success() {
            return Err(io::Error::other("diskutil failed"));
        }
        plist::from_bytes(&out.stdout).map_err(io::Error::other)
    }

    fn boot_disks() -> Vec<String> {
        #[derive(Deserialize, Default)]
        #[serde(rename_all = "PascalCase")]
        struct Root {
            #[serde(default)]
            parent_whole_disk: Option<String>,
            #[serde(default, rename = "APFSPhysicalStores")]
            stores: Vec<Store>,
        }
        #[derive(Deserialize, Default)]
        struct Store {
            #[serde(rename = "APFSPhysicalStore", default)]
            store: String,
        }
        let root: Root = plist(&["info", "-plist", "/"]).unwrap_or_default();
        let mut out: Vec<String> = root.parent_whole_disk.into_iter().collect();
        for s in root.stores {
            let whole: String = s
                .store
                .char_indices()
                .take_while(|(i, c)| *i < 4 || c.is_ascii_digit())
                .map(|(_, c)| c)
                .collect();
            out.push(whole);
        }
        out
    }

    pub(super) fn list() -> io::Result<Vec<Drive>> {
        let listing: List = plist(&["list", "-plist"])?;
        let boot = boot_disks();
        let mut drives = Vec::new();
        for disk in &listing.all_disks_and_partitions {
            let info: Info =
                plist(&["info", "-plist", &disk.device_identifier]).unwrap_or_default();
            if let Some(d) = to_drive(disk, &info, &boot) {
                drives.push(d);
            }
        }
        Ok(drives)
    }
}

/// Linux `lsblk -J -b` output.
pub mod linux_parse {
    use super::*;

    /// The top of `lsblk -J`.
    #[derive(Debug, Deserialize)]
    pub struct Lsblk {
        /// Block devices.
        pub blockdevices: Vec<Dev>,
    }

    /// One block device.
    #[derive(Debug, Deserialize)]
    pub struct Dev {
        /// `sdb`, `mmcblk0`.
        pub name: String,
        /// `/dev/sdb`.
        #[serde(default)]
        pub path: Option<String>,
        /// Size in bytes.
        #[serde(default)]
        pub size: Option<u64>,
        /// `disk`, `part`, `loop`, `rom`.
        #[serde(rename = "type", default)]
        pub kind: Option<String>,
        /// `usb`, `sata`, `nvme`, `mmc`.
        #[serde(default)]
        pub tran: Option<String>,
        /// Removable.
        #[serde(default)]
        pub rm: Option<bool>,
        /// Spinning disk.
        #[serde(default)]
        pub rota: Option<bool>,
        /// Product name.
        #[serde(default)]
        pub model: Option<String>,
        /// Volume label.
        #[serde(default)]
        pub label: Option<String>,
        /// File system type.
        #[serde(default)]
        pub fstype: Option<String>,
        /// Mount point.
        #[serde(default)]
        pub mountpoint: Option<String>,
        /// Partitions.
        #[serde(default)]
        pub children: Vec<Dev>,
    }

    fn mounts_root(d: &Dev) -> bool {
        matches!(
            d.mountpoint.as_deref(),
            Some("/") | Some("/boot") | Some("/boot/efi")
        ) || d.children.iter().any(mounts_root)
    }

    /// Builds the drive list from `lsblk` output.
    pub fn to_drives(parsed: &Lsblk) -> Vec<Drive> {
        let mut out = Vec::new();
        for d in &parsed.blockdevices {
            if !matches!(d.kind.as_deref(), Some("disk") | Some("loop")) {
                continue;
            }
            let size = d.size.unwrap_or(0);
            if size == 0 {
                continue;
            }
            let model = d.model.as_deref().unwrap_or("");
            let tran = d.tran.as_deref().unwrap_or("");
            let kind = if d.kind.as_deref() == Some("loop") {
                DriveKind::DiskImage
            } else if d.name.starts_with("mmcblk") || tran == "mmc" || looks_like_card(model) {
                DriveKind::MemoryCard
            } else if tran == "usb" || d.rm == Some(true) {
                DriveKind::UsbDrive
            } else {
                DriveKind::ThisComputer
            };
            let main = d.children.iter().max_by_key(|c| c.size.unwrap_or(0));
            let label = main.and_then(|c| c.label.as_deref()).or(d.label.as_deref());
            let chance = if kind == DriveKind::ThisComputer && d.rota == Some(false) {
                Chance::Low
            } else {
                Chance::Good
            };
            out.push(Drive {
                path: d.path.clone().unwrap_or_else(|| format!("/dev/{}", d.name)),
                name: pick_name(label, Some(model), kind),
                kind,
                size,
                format: main
                    .and_then(|c| c.fstype.clone())
                    .or_else(|| d.fstype.clone()),
                mount_point: main
                    .and_then(|c| c.mountpoint.clone())
                    .or_else(|| d.mountpoint.clone()),
                chance,
                is_boot: mounts_root(d),
            });
        }
        out
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::linux_parse::*;
    use super::*;
    use std::process::Command;

    pub(super) fn list() -> io::Result<Vec<Drive>> {
        let out = Command::new("lsblk")
            .args([
                "-J",
                "-b",
                "-o",
                "NAME,PATH,SIZE,TYPE,TRAN,RM,ROTA,MODEL,LABEL,FSTYPE,MOUNTPOINT",
            ])
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other("lsblk failed"));
        }
        let parsed: Lsblk = serde_json::from_slice(&out.stdout).map_err(io::Error::other)?;
        Ok(to_drives(&parsed))
    }
}

/// Windows PowerShell output.
pub mod windows_parse {
    use super::*;

    /// One disk as the PowerShell script prints it.
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "PascalCase")]
    pub struct Disk {
        /// Disk number, for `\\.\PhysicalDriveN`.
        pub number: u32,
        /// Product name.
        #[serde(default)]
        pub friendly_name: Option<String>,
        /// Size in bytes.
        #[serde(default)]
        pub size: u64,
        /// `USB`, `SD`, `MMC`, `NVMe`, `SATA`, `File Backed Virtual`.
        #[serde(default)]
        pub bus_type: Option<String>,
        /// True for the boot disk.
        #[serde(default)]
        pub is_boot: bool,
        /// True for SSDs, when known.
        #[serde(default)]
        pub ssd: bool,
        /// Volume label.
        #[serde(default)]
        pub label: Option<String>,
        /// File system.
        #[serde(default)]
        pub file_system: Option<String>,
        /// Drive letter.
        #[serde(default)]
        pub letter: Option<String>,
    }

    /// PowerShell prints one object bare and several as an array.
    pub fn parse(json: &[u8]) -> io::Result<Vec<Disk>> {
        let value: serde_json::Value = serde_json::from_slice(json).map_err(io::Error::other)?;
        let items = match value {
            serde_json::Value::Array(a) => a,
            serde_json::Value::Null => Vec::new(),
            other => vec![other],
        };
        Ok(items
            .into_iter()
            .filter_map(|v| serde_json::from_value(v).ok())
            .collect())
    }

    /// Builds a drive from one disk.
    pub fn to_drive(d: &Disk) -> Drive {
        let bus = d.bus_type.as_deref().unwrap_or("");
        let model = d.friendly_name.as_deref().unwrap_or("");
        let kind = if bus == "File Backed Virtual" {
            DriveKind::DiskImage
        } else if bus == "SD" || bus == "MMC" || looks_like_card(model) {
            DriveKind::MemoryCard
        } else if bus == "USB" {
            DriveKind::UsbDrive
        } else {
            DriveKind::ThisComputer
        };
        let chance = if kind == DriveKind::ThisComputer && d.ssd {
            Chance::Low
        } else {
            Chance::Good
        };
        Drive {
            path: format!(r"\\.\PhysicalDrive{}", d.number),
            name: pick_name(d.label.as_deref(), Some(model), kind),
            kind,
            size: d.size,
            format: d.file_system.clone(),
            mount_point: d
                .letter
                .as_ref()
                .filter(|l| !l.is_empty())
                .map(|l| format!("{l}:\\")),
            chance,
            is_boot: d.is_boot,
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::windows_parse::*;
    use super::*;
    use std::process::Command;

    const SCRIPT: &str = r#"Get-Disk | ForEach-Object { $d = $_; $v = Get-Partition -DiskNumber $d.Number -ErrorAction SilentlyContinue | Get-Volume -ErrorAction SilentlyContinue | Sort-Object Size -Descending | Select-Object -First 1; $p = Get-PhysicalDisk -ErrorAction SilentlyContinue | Where-Object DeviceId -eq ([string]$d.Number) | Select-Object -First 1; [pscustomobject]@{ Number = $d.Number; FriendlyName = $d.FriendlyName; Size = [uint64]$d.Size; BusType = [string]$d.BusType; IsBoot = [bool]$d.IsBoot; Ssd = ([string]$p.MediaType -eq 'SSD'); Label = $v.FileSystemLabel; FileSystem = $v.FileSystem; Letter = [string]$v.DriveLetter } } | ConvertTo-Json -Compress"#;

    pub(super) fn list() -> io::Result<Vec<Drive>> {
        let out = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other("Get-Disk failed"));
        }
        Ok(parse(&out.stdout)?.iter().map(to_drive).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC_LIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>AllDisksAndPartitions</key><array>
 <dict><key>Content</key><string>GUID_partition_scheme</string><key>DeviceIdentifier</key><string>disk0</string>
  <key>Partitions</key><array>
   <dict><key>Content</key><string>Apple_APFS_ISC</string><key>Size</key><integer>524288000</integer></dict>
   <dict><key>Content</key><string>Apple_APFS</string><key>Size</key><integer>994662584320</integer></dict>
  </array><key>Size</key><integer>1000555581440</integer></dict>
 <dict><key>Content</key><string>FDisk_partition_scheme</string><key>DeviceIdentifier</key><string>disk4</string>
  <key>Partitions</key><array>
   <dict><key>Content</key><string>Windows_NTFS</string><key>MountPoint</key><string>/Volumes/EOS_DIGITAL</string>
    <key>Size</key><integer>63847792640</integer><key>VolumeName</key><string>EOS_DIGITAL</string></dict>
  </array><key>Size</key><integer>63864569856</integer></dict>
</array></dict></plist>"#;

    #[test]
    fn macos_card_and_internal() {
        let list: macos_parse::List = plist::from_bytes(MAC_LIST.as_bytes()).unwrap();
        let internal = macos_parse::Info {
            bus_protocol: Some("Apple Fabric".into()),
            internal: true,
            solid_state: true,
            media_name: Some("APPLE SSD AP1024Z".into()),
            ..Default::default()
        };
        let card = macos_parse::Info {
            bus_protocol: Some("USB".into()),
            removable_media: true,
            media_name: Some("SD Card Reader".into()),
            virtual_or_physical: Some("Physical".into()),
            ..Default::default()
        };
        let boot = vec!["disk0".to_string()];
        let d0 =
            macos_parse::to_drive(&list.all_disks_and_partitions[0], &internal, &boot).unwrap();
        let d4 = macos_parse::to_drive(&list.all_disks_and_partitions[1], &card, &boot).unwrap();
        assert_eq!(d0.kind, DriveKind::ThisComputer);
        assert_eq!(d0.chance, Chance::Low);
        assert!(d0.is_boot);
        assert_eq!(d4.kind, DriveKind::MemoryCard);
        assert_eq!(d4.name, "EOS_DIGITAL");
        assert_eq!(d4.path, "/dev/disk4");
        assert_eq!(d4.mount_point.as_deref(), Some("/Volumes/EOS_DIGITAL"));
        let mut all = vec![d0, d4];
        sort(&mut all);
        assert_eq!(all[0].kind, DriveKind::MemoryCard);
    }

    #[test]
    fn macos_hides_apfs_containers() {
        let disk = macos_parse::WholeDisk {
            device_identifier: "disk3".into(),
            size: 1,
            partitions: vec![],
            volume_name: None,
            mount_point: None,
            content: Some("Apple_APFS_Container".into()),
        };
        assert!(macos_parse::to_drive(&disk, &Default::default(), &[]).is_none());
    }

    #[test]
    fn linux_lsblk() {
        let json = br#"{"blockdevices":[
          {"name":"nvme0n1","path":"/dev/nvme0n1","size":512110190592,"type":"disk","tran":"nvme","rm":false,"rota":false,"model":"Samsung SSD 980","label":null,"fstype":null,"mountpoint":null,
           "children":[{"name":"nvme0n1p2","path":"/dev/nvme0n1p2","size":511000000000,"type":"part","tran":null,"rm":false,"rota":false,"model":null,"label":null,"fstype":"ext4","mountpoint":"/"}]},
          {"name":"sdb","path":"/dev/sdb","size":31914983424,"type":"disk","tran":"usb","rm":true,"rota":false,"model":"Multi-Card","label":null,"fstype":null,"mountpoint":null,
           "children":[{"name":"sdb1","path":"/dev/sdb1","size":31910000000,"type":"part","tran":null,"rm":true,"rota":false,"model":null,"label":"NIKON Z 6","fstype":"exfat","mountpoint":"/media/me/NIKON Z 6"}]},
          {"name":"sdc","path":"/dev/sdc","size":1000204886016,"type":"disk","tran":"usb","rm":false,"rota":true,"model":"Expansion","label":null,"fstype":null,"mountpoint":null,"children":[]}
        ]}"#;
        let parsed: linux_parse::Lsblk = serde_json::from_slice(json).unwrap();
        let drives = linux_parse::to_drives(&parsed);
        assert_eq!(drives.len(), 3);
        assert_eq!(drives[0].kind, DriveKind::ThisComputer);
        assert!(drives[0].is_boot);
        assert_eq!(drives[0].chance, Chance::Low);
        assert_eq!(drives[1].kind, DriveKind::MemoryCard);
        assert_eq!(drives[1].name, "NIKON Z 6");
        assert_eq!(drives[2].kind, DriveKind::UsbDrive);
        assert_eq!(drives[2].name, "Expansion");
    }

    #[test]
    fn windows_get_disk() {
        let one = br#"{"Number":2,"FriendlyName":"Generic STORAGE DEVICE","Size":63864569856,"BusType":"SD","IsBoot":false,"Ssd":false,"Label":"","FileSystem":"exFAT","Letter":"E"}"#;
        let disks = windows_parse::parse(one).unwrap();
        let d = windows_parse::to_drive(&disks[0]);
        assert_eq!(d.kind, DriveKind::MemoryCard);
        assert_eq!(d.name, "Memory card");
        assert_eq!(d.path, r"\\.\PhysicalDrive2");
        assert_eq!(d.mount_point.as_deref(), Some("E:\\"));
        let many = br#"[{"Number":0,"FriendlyName":"WD SN770","Size":1,"BusType":"NVMe","IsBoot":true,"Ssd":true},{"Number":1,"FriendlyName":"SanDisk Extreme","Size":2,"BusType":"USB"}]"#;
        let disks = windows_parse::parse(many).unwrap();
        assert_eq!(disks.len(), 2);
        assert_eq!(windows_parse::to_drive(&disks[0]).chance, Chance::Low);
        assert_eq!(windows_parse::to_drive(&disks[1]).kind, DriveKind::UsbDrive);
    }
}
