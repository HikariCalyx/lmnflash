//! Reads device information from a connected fastboot device (USB), used to
//! pre-fill the RETCN lookup form.

use crate::firmware::Platform;
use std::collections::HashMap;

/// Values read from `fastboot getvar all` that map onto the RETCN form.
#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub serial_number: String,
    pub imei: String,
    pub model: String,
    pub carrier: String,
    pub fingerprint: String,
    pub fsg_version: String,
    /// Chipset platform, when it can be inferred from the device variables.
    pub platform: Option<Platform>,
    /// SIM slot count (1 or 2), when the device reports it via the
    /// `oem hw dualsim` command.
    pub sim_count: Option<u8>,
}

/// A supported (Motorola) fastboot device, with the identity variables read
/// from `fastboot getvar all`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceEntry {
    /// Serial number (`serialno`), used to connect to the device.
    pub serial: String,
    /// XT model code (`sku`), e.g. `XT2451-2`.
    pub model: String,
    /// Project codename (`product`), e.g. `arcfox`.
    pub codename: String,
}

impl DeviceEntry {
    /// Label for the device lists: `serial (XT code, codename)`.
    ///
    /// Whatever the bootloader did not report is omitted (as is a codename
    /// that merely repeats the model code), so the label is just the serial
    /// when the extra variables are unavailable. Several attached phones of
    /// the same model are told apart by their serial number, which always
    /// comes first.
    pub fn label(&self) -> String {
        let model = self.model.trim();
        let codename = self.codename.trim();

        let mut details: Vec<&str> = Vec::new();
        if !model.is_empty() {
            details.push(model);
        }
        if !codename.is_empty() && !codename.eq_ignore_ascii_case(model) {
            details.push(codename);
        }

        if details.is_empty() {
            self.serial.clone()
        } else {
            format!("{} ({})", self.serial, details.join(", "))
        }
    }
}

/// Fastboot devices found on the USB bus.
#[derive(Debug, Clone)]
pub struct DeviceList {
    /// Supported (Motorola) devices, in discovery order.
    pub devices: Vec<DeviceEntry>,
    /// Total number of fastboot devices found, including unsupported ones.
    pub total: usize,
}

/// Lists all connected Motorola fastboot devices (other vendors are filtered
/// out).
pub fn list_devices() -> Result<DeviceList, String> {
    let serials = fastboot::FastbootDevice::list_devices()?;
    let total = serials.len();

    let mut devices = Vec::new();
    for serial in serials {
        if let Some(device) = read_device_entry(&serial) {
            devices.push(device);
        }
    }

    Ok(DeviceList { devices, total })
}

/// Reads a device's identity variables, or `None` when it is not a Motorola
/// device (or cannot be queried).
fn read_device_entry(serial: &str) -> Option<DeviceEntry> {
    let device = fastboot::FastbootDevice::connect(serial).ok()?;
    let variables = parse_getvar_all(&device.getvar_all().ok()?);

    if !is_motorola(&variables) {
        return None;
    }

    Some(DeviceEntry {
        serial: serial.to_string(),
        model: variables.get("sku").cloned().unwrap_or_default(),
        codename: variables.get("product").cloned().unwrap_or_default(),
    })
}

/// The variables Motorola bootloaders report the carrier/region code in.
///
/// `cid` is the usual one; bootloaders that do not answer it use the name of
/// the storage the phone has — `ufs_cid` on a UFS unit, `emmc_cid` on an eMMC
/// one.
const CID_VARIABLES: [&str; 3] = ["cid", "ufs_cid", "emmc_cid"];

/// The carrier/region code a device reports (`0x0032`), normalized.
///
/// The usual variable name is tried first, then the storage-specific ones.
fn read_cid(read: impl Fn(&str) -> Option<String>) -> Option<String> {
    CID_VARIABLES
        .iter()
        .find_map(|name| read(name))
        .map(|cid| crate::flashfile::normalize_cid(&cid))
}

/// [`read_cid`] over a `getvar all` map, where an empty value is a value the
/// bootloader does not have.
fn read_cid_value(variables: &HashMap<String, String>) -> Option<String> {
    read_cid(|name| {
        let value = variables.get(name)?.trim();

        (!value.is_empty()).then(|| value.to_owned())
    })
}

/// True if the variables identify a Motorola (Lenovo) device.
///
/// Motorola bootloaders always report the carrier code (`cid`, or `ufs_cid` /
/// `emmc_cid` on devices that only expose the storage-specific name), which
/// other vendors' fastboot implementations do not provide.
fn is_motorola(variables: &HashMap<String, String>) -> bool {
    read_cid_value(variables).is_some()
}

/// A fastboot device of any vendor, with the `product` it reports — what the
/// "Single Partition Flash" dialog offers for selection.
///
/// Unlike [`DeviceEntry`] this asks for nothing but the product name, and it
/// keeps devices the Motorola filter would drop: a phone that was switched to
/// userspace fastboot (`fastbootd`) stops answering `cid`, and it is exactly
/// that device the dialog is then working on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSummary {
    /// USB serial, used to connect to the device.
    pub serial: String,
    /// Product codename (`product`), when the device reports one.
    pub product: String,
}

impl DeviceSummary {
    /// `serial (product)`, or just the serial when there is no product name.
    pub fn label(&self) -> String {
        let product = self.product.trim();

        if product.is_empty() {
            self.serial.clone()
        } else {
            format!("{} ({})", self.serial, product)
        }
    }
}

/// Lists every connected fastboot device, whatever vendor it is.
pub fn list_all_devices() -> Result<Vec<DeviceSummary>, String> {
    let serials = fastboot::FastbootDevice::list_devices()?;
    let mut devices = Vec::with_capacity(serials.len());

    for serial in serials {
        // The product name is a convenience of the label, so a device that
        // does not answer is still listed (by its serial).
        let product = fastboot::FastbootDevice::connect(&serial)
            .ok()
            .and_then(|device| getvar_value(&device, "product").ok())
            .map(|product| product.trim().to_owned())
            .unwrap_or_default();

        devices.push(DeviceSummary { serial, product });
    }

    Ok(devices)
}

/// What a Multi Flashing session has to know about a device it just found.
///
/// It is read in one connection and one `getvar all`, which reports all of it:
/// a session looks at the bus every second, so the identity of a device is read
/// once, when it appears, rather than polled.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceFacts {
    /// XT model code (`sku`), e.g. `XT2451-2`.
    pub xt_code: Option<String>,
    /// Carrier/region code (`cid`, or `ufs_cid` / `emmc_cid` on devices that
    /// only report the storage-specific name), normalized (`0x0032`). A device
    /// that does not report one is not a Motorola phone (see
    /// [`DeviceFacts::is_motorola`]).
    pub cid: Option<String>,
    /// Bootloader unlock state, as the bootloader spells it (`flashing_unlocked`
    /// …). Kept raw: what it is put into is a log line.
    pub securestate: Option<String>,
    /// Project codename (`product`), e.g. `arcfox`.
    pub product: Option<String>,
}

impl DeviceFacts {
    /// Whether this is a device the app supports.
    pub fn is_motorola(&self) -> bool {
        self.cid.is_some()
    }

    /// The unlock state, parsed: what decides whether a preset may be flashed
    /// to it. A bootloader that reports a state this app does not know counts
    /// as unknown, which only a custom condition can accept.
    pub fn state(&self) -> Option<SecureState> {
        self.securestate.as_deref().and_then(SecureState::parse)
    }
}

/// Reads what a Multi Flashing session needs from one device.
///
/// A device that answers at all is reported; whether the app supports it is
/// what [`DeviceFacts::is_motorola`] says.
pub fn read_device_facts(serial: &str) -> Result<DeviceFacts, String> {
    let device = fastboot::FastbootDevice::connect(serial)?;
    let variables = parse_getvar_all(&device.getvar_all()?);

    // An empty value is a value the bootloader does not have: it is reported as
    // the empty string it sent, which is not an identity.
    let read = |name: &str| -> Option<String> {
        let value = variables.get(name)?.trim();

        (!value.is_empty()).then(|| value.to_owned())
    };

    Ok(DeviceFacts {
        xt_code: read("sku"),
        // Normalized so it can be compared with the CID of a firmware package,
        // which is read from a `flashfile.xml` in the same form.
        cid: read_cid_value(&variables),
        securestate: read("securestate"),
        product: read("product"),
    })
}

/// Connects to the fastboot device with the given serial and reads its
/// variables, returning the values mapped onto the RETCN form.
pub fn read_device_info(serial: &str) -> Result<DeviceInfo, String> {
    let device = fastboot::FastbootDevice::connect(serial)?;
    let variables = parse_getvar_all(&device.getvar_all()?);

    if !is_motorola(&variables) {
        return Err("device is not supported (not a Motorola device)".to_string());
    }

    let get = |candidates: &[&str]| {
        candidates
            .iter()
            .find_map(|key| variables.get(*key).cloned())
            .unwrap_or_default()
    };

    let fsg_version = get(&[
        "fsg-id",
        "fsg-version",
        "fsgid",
        "fsgversion",
        "fsg-version.qcom",
        "fsgVersion.qcom",
    ]);

    // Fall back to any variable whose name mentions "fsg".
    let fsg_version = if fsg_version.is_empty() {
        variables
            .iter()
            .find(|(key, _)| key.to_ascii_lowercase().contains("fsg"))
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    } else {
        fsg_version
    };

    // Otherwise derive it from `version-baseband`: the value carries the
    // modem build first, then the FSG version
    // (e.g. `M8635_… ARCFOX_PVT1_NADSDS_CUST`).
    let fsg_version = if fsg_version.is_empty() {
        fsg_from_baseband(&get(&["version-baseband"]))
    } else {
        fsg_version
    };

    if fsg_version.is_empty() && cfg!(debug_assertions) {
        eprintln!("[fastboot] no fsg key found; variables: {variables:?}");
    }

    let serial_number = get(&["serialno"]);
    let serial_number = if serial_number.is_empty() {
        serial.to_string()
    } else {
        serial_number
    };

    let platform = detect_platform(&variables);

    // Query the SIM slot count directly via the OEM command
    // `fastboot oem hw dualsim`, which reports `dualsim: true` on dual-SIM
    // hardware (works regardless of chipset). Bootloaders that don't support
    // the command leave the count unknown.
    let sim_count = device
        .oem_info("hw dualsim")
        .ok()
        .and_then(|lines| parse_dualsim(&lines));

    Ok(DeviceInfo {
        serial_number,
        imei: get(&["imei"]),
        model: get(&["sku", "product"]),
        carrier: get(&["ro.carrier", "carrier"]),
        fingerprint: get(&["ro.build.fingerprint", "fingerprint", "ro.fingerprint"]),
        fsg_version,
        platform,
        sim_count,
    })
}

/// Variables a bootloader names its chipset in, most telling first.
const PLATFORM_VARIABLES: &[&str] = &[
    "cpu",
    "soc",
    "chipset",
    "platform",
    "ro.board.platform",
    "ro.hardware",
    "ro.boot.hardware",
    "ro.boot.hardware.platform",
];

/// Parts a Qualcomm chipset is reported under.
const QUALCOMM_NAMES: &[&str] = &[
    "qcom",
    "qualcomm",
    "snapdragon",
    "sm_",
    "msm",
    "apq",
    "sdm",
    "qcm",
    "qsc",
    "sc7",
];

/// Parts a MediaTek chipset is reported under.
const MEDIATEK_NAMES: &[&str] = &["mediatek", "dimensity", "mtk"];

/// True when a chipset name looks like a Qualcomm part.
fn is_qualcomm_name(value: &str) -> bool {
    let value = value.to_ascii_lowercase();

    QUALCOMM_NAMES.iter().any(|name| value.contains(name))
}

/// True when a chipset name looks like a MediaTek part (`MT6833`, `MTK6789`,
/// `Dimensity 9000`, `MediaTek MT6789`).
fn is_mediatek_name(value: &str) -> bool {
    let value = value.to_ascii_lowercase();

    MEDIATEK_NAMES.iter().any(|name| value.contains(name))
        || (value.starts_with("mt") && value.chars().nth(2).is_some_and(|c| c.is_ascii_digit()))
}

/// Detects the chipset platform from the device variables.
fn detect_platform(variables: &HashMap<String, String>) -> Option<Platform> {
    let qualcomm = variables
        .keys()
        .any(|key| key.starts_with("ro.build.version.qcom"))
        || chipset_names(variables).any(is_qualcomm_name);

    let mediatek = variables
        .keys()
        .any(|key| key.to_ascii_lowercase().contains("mediatek"))
        || chipset_names(variables).any(is_mediatek_name);

    match (qualcomm, mediatek) {
        (true, false) => Some(Platform::Qualcomm),
        (false, true) => Some(Platform::MediaTek),
        _ => None,
    }
}

/// The values of the variables a bootloader may name its chipset in.
fn chipset_names(variables: &HashMap<String, String>) -> impl Iterator<Item = &str> {
    PLATFORM_VARIABLES
        .iter()
        .filter_map(|name| variables.get(*name))
        .map(String::as_str)
}

/// Parses `getvar all` output lines like `(bootloader) key: value`.
///
/// Long values are split across USB packets and reported as `key[0]`,
/// `key[1]`, … — those parts are stored as a single value joined in
/// index order.
fn parse_getvar_all(lines: &[String]) -> HashMap<String, String> {
    let mut parts: HashMap<String, Vec<(usize, String)>> = HashMap::new();

    for line in lines {
        let line = line.strip_prefix("(bootloader)").unwrap_or(line).trim();

        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim().to_string();

        if let Some((base, index)) = split_indexed_key(key) {
            parts.entry(base).or_default().push((index, value));
        } else {
            parts
                .entry(key.to_string())
                .or_default()
                .push((0, value));
        }
    }

    parts
        .into_iter()
        .map(|(key, mut values)| {
            values.sort_by_key(|(index, _)| *index);
            let joined = values
                .into_iter()
                .map(|(_, value)| value)
                .collect::<Vec<_>>()
                .join("");

            (key, joined)
        })
        .collect()
}

/// Splits an indexed key like `ro.build.fingerprint[2]` into its base name
/// and index.
fn split_indexed_key(key: &str) -> Option<(String, usize)> {
    let open = key.rfind('[')?;
    if !key.ends_with(']') {
        return None;
    }

    let index: usize = key[open + 1..key.len() - 1].parse().ok()?;

    Some((key[..open].to_string(), index))
}

/// Derives the FSG version from the joined `version-baseband` value:
/// everything after the first whitespace-separated token
/// (e.g. `M8635_… ARCFOX_PVT1_NADSDS_CUST` → `ARCFOX_PVT1_NADSDS_CUST`).
fn fsg_from_baseband(baseband: &str) -> String {
    baseband
        .split_once(' ')
        .map(|(_, rest)| rest.trim().to_string())
        .unwrap_or_default()
}

/// Parses the SIM slot count from the `oem hw dualsim` response lines
/// (e.g. `dualsim: true` → Dual, `dualsim: false` → Single). Also accepts
/// numeric values (`1`, `2`, `0x2`, …) for bootloaders that report a count.
fn parse_dualsim(lines: &[String]) -> Option<u8> {
    let text = lines.join("\n").to_ascii_lowercase();

    if text.contains("true") {
        return Some(2);
    }
    if text.contains("false") {
        return Some(1);
    }

    lines
        .iter()
        .flat_map(|line| line.split([':', '=', ' ']))
        .find_map(|token| {
            let token = token.trim();
            let value = if let Some(hex) = token.strip_prefix("0x") {
                u8::from_str_radix(hex, 16).ok()?
            } else {
                token.parse::<u8>().ok()?
            };

            matches!(value, 1 | 2).then_some(value)
        })
}

/// Motorola's bootloader-unlock request page, where the Device ID is
/// submitted to receive the unique unlock key.
pub const UNLOCK_PAGE_URL: &str =
    "https://en-us.support.motorola.com/app/standalone/bootloader/unlock-your-device-b";

/// Parses the INFO payloads of `fastboot oem get_unlock_data` into the
/// Device ID.
///
/// Bootloaders reply in one of two shapes:
/// - modern ones return a single line prefixed `Unlock data:` that already
///   holds the whole ID (`Unlock data:3A95…&#…`); the label is stripped;
/// - older ones return the raw chunks, one per line (`0A4004…`, …), which
///   are concatenated.
///
/// A "Failed to get unlock data." notice is surfaced as an error instead of
/// being treated as part of the ID.
fn parse_unlock_data(lines: &[String]) -> Result<String, String> {
    let mut data = String::new();

    for line in lines {
        let text = line.trim();

        if text.to_ascii_lowercase().contains("failed to get unlock data") {
            return Err(
                "Failed to get unlock data: the device did not return its Device ID.".to_string(),
            );
        }

        // Strip an optional case-insensitive "Unlock data:" label.
        let lower = text.to_ascii_lowercase();
        let body = match lower.find("unlock data:") {
            Some(start) => &text[start + "unlock data:".len()..],
            None => text,
        };
        data.push_str(body);
    }

    if data.is_empty() {
        return Err("No unlock data returned by the device.".to_string());
    }

    Ok(data)
}

/// Runs `fastboot oem get_unlock_data` and returns the Device ID.
pub fn read_unlock_data(serial: &str) -> Result<String, String> {
    let device = fastboot::FastbootDevice::connect(serial)?;
    let lines = device.oem_info("get_unlock_data")?;
    parse_unlock_data(&lines)
}

/// Why sending the unlock key to the bootloader failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnlockFailure {
    /// The bootloader refuses because "OEM unlocking" is disabled in Android
    /// Developer Options.
    OemUnlockingDisabled,
    /// The user declined the on-device unlock confirmation (or it timed out);
    /// Motorola answers with an empty `FAILED (remote: '')` and no INFO.
    Cancelled,
    /// The unlock key was rejected (INFO "Code validation failure").
    WrongKey,
    /// The bootloader reports the device is already unlocked, so the unlock
    /// command is a no-op (e.g. `Already Unlocked`).
    AlreadyUnlocked,
    /// Any other failure, carrying the bootloader's raw message.
    Other(String),
}

/// Sends the Motorola unlock command (`fastboot oem unlock <key>`, or the`r
/// `custom_os_unlock` sequence on newer devices) and returns
/// any INFO/OKAY text the bootloader reported.
///
/// The reply is classified so the UI can guide the user: a developer-option
/// notice (`Check 'OEM unlocking'…` / `Check 'Allow OEM Unlock'…`) becomes
/// [`UnlockFailure::OemUnlockingDisabled`], `Code validation failure` becomes
/// [`UnlockFailure::WrongKey`], an empty failure becomes
/// [`UnlockFailure::Cancelled`], and everything else is
/// [`UnlockFailure::Other`] with the raw message.
///
/// Note that MediaTek bootloaders answer `OKAY` even when they only remind
/// the user to enable the developer option, or when the key is wrong
/// (`Code validation failure.`); those OKAY-but-not-unlocked replies are
/// detected too. An *empty* OKAY means the user declined / timed out on
/// MediaTek, but is a normal success on Qualcomm — so the device platform is
/// detected first (reusing `detect_platform`) to disambiguate.
pub fn unlock_bootloader(serial: &str, key: &str) -> Result<String, UnlockFailure> {
    let device = fastboot::FastbootDevice::connect(serial).map_err(UnlockFailure::Other)?;

    // Best-effort platform detection: MediaTek answers a bare OKAY when the
    // user declines the unlock prompt (or times out), whereas Qualcomm FAILs
    // in that situation — so an empty OKAY means different things per vendor.
    let platform = device
        .getvar_all()
        .ok()
        .map(|lines| parse_getvar_all(&lines))
        .and_then(|variables| detect_platform(&variables));

    unlock_with_fallback(
        |command| device.oem_info_with_fail_details(command),
        key.trim(),
        platform,
    )
}

/// Runs the unlock procedure through `run`, which sends one `fastboot oem
/// <command>` and returns its INFO/OKAY lines or the failure text.
///
/// Newer devices refuse `oem unlock <key>` with "This product is eligible for
/// custom_os_unlock: please use that command instead." and need:
///
/// ```text
/// fastboot oem custom_os_unlock <key>
/// fastboot oem custom_os_lock_agree_to_limited_liability_clause
/// fastboot oem custom_os_unlock <key>
/// ```
///
/// That sequence is tried first. The reply to its first command is only used
/// when it is a definite blocker (developer toggle off, wrong key, already
/// unlocked), because eligible devices are expected to answer it with a
/// notice rather than an unlock. If the clause command is rejected, the
/// device does not support `custom_os_unlock` and the classic `oem unlock
/// <key>` is sent instead. Once the clause was accepted, the reply to the final
/// command is the result, so a declined prompt is not retried the old way.
fn unlock_with_fallback<F>(
    run: F,
    key: &str,
    platform: Option<crate::firmware::Platform>,
) -> Result<String, UnlockFailure>
where
    F: Fn(&str) -> Result<Vec<String>, String>,
{
    let custom = format!("custom_os_unlock {key}");

    match run(&custom) {
        Ok(lines) => {
            if let Err(
                failure @ (UnlockFailure::OemUnlockingDisabled
                | UnlockFailure::WrongKey
                | UnlockFailure::AlreadyUnlocked),
            ) = unlock_reply(lines.join("\n"), platform)
            {
                return Err(failure);
            }
        }
        Err(message) => match classify_unlock_failure(&message) {
            failure @ (UnlockFailure::OemUnlockingDisabled
            | UnlockFailure::WrongKey
            | UnlockFailure::AlreadyUnlocked) => return Err(failure),
            _ => {}
        },
    }

    if run("custom_os_lock_agree_to_limited_liability_clause").is_ok() {
        return match run(&custom) {
            Ok(lines) => unlock_reply(lines.join("\n"), platform),
            Err(message) => Err(classify_unlock_failure(&message)),
        };
    }

    match run(&format!("unlock {key}")) {
        Ok(lines) => unlock_reply(lines.join("\n"), platform),
        Err(message) => Err(classify_unlock_failure(&message)),
    }
}

/// True when a reply mentions the Developer Options toggle that must be
/// enabled first. Qualcomm word it as "Check 'OEM unlocking'…", MediaTek as
/// "Check 'Allow OEM Unlock'…".
fn mentions_developer_toggle(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("oem unlocking") || lower.contains("allow oem unlock")
}

/// Turns a successful (OKAY) unlock response into a result. An OKAY does NOT
/// always mean the bootloader was unlocked:
///
/// - MediaTek reminds the user to enable the developer option
///   (`Check 'Allow OEM Unlock'…`) or rejects a wrong key
///   (`Code validation failure.`) while still answering OKAY;
/// - if the user declines the on-device prompt (or it times out), MediaTek
///   answers a bare OKAY with **no** message — and no unlock happens
///   (Qualcomm FAILs instead, so an empty OKAY there is a success);
/// - a confirmed unlock is the one that carries an extra message (e.g.
///   `Bootloader unlock success`) before the OKAY.
fn unlock_reply(
    text: String,
    platform: Option<crate::firmware::Platform>,
) -> Result<String, UnlockFailure> {
    if mentions_developer_toggle(&text) {
        Err(UnlockFailure::OemUnlockingDisabled)
    } else if text.to_ascii_lowercase().contains("code validation failure") {
        Err(UnlockFailure::WrongKey)
    } else if text.to_ascii_lowercase().contains("already unlock") {
        // The bootloader reports the phone is already unlocked (e.g. "Already
        // Unlocked") — nothing to do, but it is not an error either.
        Err(UnlockFailure::AlreadyUnlocked)
    } else if text.trim().is_empty() {
        // Empty OKAY = declined / timeout on MediaTek; a genuine success on
        // Qualcomm (or when the platform could not be detected).
        match platform {
            Some(crate::firmware::Platform::MediaTek) => Err(UnlockFailure::Cancelled),
            _ => Ok(text),
        }
    } else {
        // Non-empty OKAY without a blocker notice = the unlock happened.
        Ok(text)
    }
}

/// Maps a bootloader failure message to an [`UnlockFailure`] kind. Motorola
/// bootloaders preface the FAILED packet with INFO lines such as
/// `Check 'OEM unlocking' in Android Settings > Developer` or
/// `Code validation failure`; declining the on-device prompt (or a timeout)
/// yields an empty FAILED with no INFO lines.
fn classify_unlock_failure(message: &str) -> UnlockFailure {
    let lower = message.to_ascii_lowercase();

    if mentions_developer_toggle(message) {
        UnlockFailure::OemUnlockingDisabled
    } else if lower.contains("code validation failure") {
        UnlockFailure::WrongKey
    } else if lower.contains("already unlock") {
        // The device is already unlocked (e.g. `FAILED (remote: 'Already
        // Unlocked')`), so the command was a no-op.
        UnlockFailure::AlreadyUnlocked
    } else if message.trim().is_empty() {
        UnlockFailure::Cancelled
    } else {
        UnlockFailure::Other(message.to_string())
    }
}

/// The device variables read to decide whether a factory reset is allowed.
///
/// All three are queried with `fastboot getvar <name>`:
/// - `securestate` must not be `flashing_locked` — that is the only unlock
///   state which refuses a factory data reset, while `oem_locked`,
///   `flashing_unlocked` and `engineering` all allow it;
/// - `fdr-allowed` must be `yes` — the bootloader has to permit a factory
///   data reset;
/// - `frp-state` reports whether Google's Factory Reset Protection is armed,
///   which the bootloader does **not** erase. It never blocks the reset, it
///   only makes the UI warn first.
///
/// There is deliberately no fastbootD check: a phone running fastbootD is
/// not found by [`list_devices`] at all, so it never reaches these checks —
/// it has to be restarted into the bootloader first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactoryResetCheck {
    /// `getvar securestate` — `oem_locked` / `flashing_unlocked` /
    /// `engineering` / `flashing_locked`.
    pub secure_state: String,
    /// `getvar fdr-allowed` — `yes` when a factory data reset is permitted.
    pub fdr_allowed: String,
    /// `getvar frp-state` — e.g. `no protection (0)` when nothing is armed
    /// and `no protection (272)` on a phone with a Google account signed in.
    pub frp_state: String,
}

/// A device requirement that blocks a factory reset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactoryResetBlocker {
    /// The bootloader reports `securestate: flashing_locked`, the one unlock
    /// state that refuses a factory data reset.
    Locked,
    /// The bootloader refuses the factory reset (`fdr-allowed: no`).
    FdrNotAllowed,
}

impl FactoryResetCheck {
    /// `Some(blocker)` when a requirement is not met, `None` when the device
    /// may be factory reset.
    pub fn blocker(&self) -> Option<FactoryResetBlocker> {
        if is_flashing_locked(&self.secure_state) {
            Some(FactoryResetBlocker::Locked)
        } else if !fdr_is_allowed(&self.fdr_allowed) {
            Some(FactoryResetBlocker::FdrNotAllowed)
        } else {
            None
        }
    }

    /// `true` when Google's Factory Reset Protection is armed.
    ///
    /// The bootloader reports `frp-state` as free-form text whose meaningful
    /// part is the code in parentheses: `no protection (0)` when nothing is
    /// armed, `no protection (272)` on a phone with a Google account signed
    /// in (the wording is boilerplate). Erasing `userdata` from the
    /// bootloader does **not** clear that protection, so the UI warns
    /// whenever the code is not `0` — including when the variable is missing
    /// or unreadable, rather than letting the user be surprised by the
    /// Google sign-in prompt after the reset.
    pub fn frp_protected(&self) -> bool {
        frp_code(&self.frp_state) != Some(0)
    }
}

/// Extracts the code from an `frp-state` value: the number in parentheses
/// (`no protection (272)` → `272`), or a bare number when there is none.
/// `None` when no number can be read at all.
fn frp_code(state: &str) -> Option<u32> {
    let value = normalize_variable(state);

    let code = match (value.rfind('('), value.rfind(')')) {
        (Some(open), Some(close)) if close > open => &value[open + 1..close],
        _ => value.as_str(),
    };

    code.trim().parse().ok()
}

/// Trims and lower-cases a `getvar` value for comparison.
fn normalize_variable(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

/// True when `securestate` is the single unlock state that refuses a factory
/// data reset.
///
/// A Motorola bootloader reports one of four unlock states — `oem_locked`
/// (factory-locked), `flashing_unlocked`, `engineering` and `flashing_locked`
/// — and only `flashing_locked` blocks `erase`. Note that `oem_locked` *also*
/// ends in `locked`, so the value has to be matched exactly instead of by
/// substring.
fn is_flashing_locked(value: &str) -> bool {
    normalize_variable(value) == "flashing_locked"
}

/// True when `fdr-allowed` permits a factory data reset. Every other answer
/// (including a missing or unrecognized one) blocks it.
fn fdr_is_allowed(value: &str) -> bool {
    matches!(normalize_variable(value).as_str(), "yes" | "true" | "1")
}

/// The bootloader unlock state a device reports in `securestate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecureState {
    /// `oem_locked`: the stock, never-unlocked state.
    Locked,
    /// `flashing_unlocked`: the bootloader was unlocked and may flash.
    Unlocked,
    /// `flashing_locked`: the bootloader was unlocked once and has been
    /// relocked.
    Relocked,
    /// `engineering`: a factory/prototype bootloader.
    Engineering,
}

impl SecureState {
    /// Parses a `securestate` value. Anything unexpected answers `None`, so
    /// the caller can show what the bootloader actually reported.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "oem_locked" => Some(Self::Locked),
            "flashing_unlocked" => Some(Self::Unlocked),
            "flashing_locked" => Some(Self::Relocked),
            "engineering" => Some(Self::Engineering),
            _ => None,
        }
    }

    /// The value a bootloader reports for this state (`oem_locked`, …).
    ///
    /// It is also the spelling a saved Multi Flashing preset stores, so such a
    /// file stays readable without knowing this program's internals.
    pub fn raw(self) -> &'static str {
        match self {
            Self::Locked => "oem_locked",
            Self::Unlocked => "flashing_unlocked",
            Self::Relocked => "flashing_locked",
            Self::Engineering => "engineering",
        }
    }

    /// FTL id of the localized name of this state.
    pub fn message_id(self) -> &'static str {
        match self {
            Self::Locked => "firmware-flash-securestate-locked",
            Self::Unlocked => "firmware-flash-securestate-unlocked",
            Self::Relocked => "firmware-flash-securestate-relocked",
            Self::Engineering => "firmware-flash-securestate-engineering",
        }
    }

    /// Whether the bootloader acts on the carrier/region CID at all.
    ///
    /// An engineering (factory/prototype) bootloader ignores it, so firmware
    /// of any region can be flashed to such a unit — its CID must not be
    /// compared with the one a package is made for.
    pub fn ignores_cid(self) -> bool {
        matches!(self, Self::Engineering)
    }
}

/// The device facts the Firmware Flash dialog shows for the selected phone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceVars {
    /// Bootloader state (`securestate`) as the bootloader reports it.
    pub securestate: Option<String>,
    /// Carrier/region code (`cid`, or `ufs_cid` / `emmc_cid` where the
    /// bootloader only reports the storage-specific name), e.g. `0x0032`.
    pub cid: Option<String>,
    /// Product codename (`product`), e.g. `arcfox`.
    pub product: Option<String>,
    /// Region/operator the unit was built for (`ro.carrier`), e.g. `retus`.
    pub carrier: Option<String>,
    /// `is-userspace`: `yes` in userspace fastboot (`fastbootd`), `no` in the
    /// bootloader. `None` when the bootloader does not answer the variable at
    /// all — never an empty string.
    pub is_userspace: Option<String>,
    /// The slot the phone is running from (`current-slot`), e.g. `a` or
    /// `_a`. `None` when the bootloader does not know the variable — a device
    /// without A/B slots has no other slot to switch to.
    pub current_slot: Option<String>,
}

/// The commands the "Read Info" view runs on the selected phone, in order,
/// written the way they are shown.
const INFO_COMMANDS: &[&str] = &[
    "getvar all",
    "oem hw",
    "oem build-signature",
    "oem read_sv",
    "oem config",
];

/// Runs [`INFO_COMMANDS`] on one device and returns everything they report,
/// each command line followed by its output.
///
/// A command the bootloader does not know is reported in place of its output
/// rather than failing the read: the other commands still have something to
/// say about the phone.
pub fn read_info_lines(serial: &str) -> Result<Vec<String>, String> {
    let device = fastboot::FastbootDevice::connect(serial)?;
    let mut lines = Vec::new();

    for command in INFO_COMMANDS {
        if !lines.is_empty() {
            lines.push(String::new());
        }

        lines.push(format!("> {command}"));

        match run_info_command(&device, command) {
            // A value longer than one USB packet arrives as `key[0]`, `key[1]`,
            // …, which is unreadable until the parts are put back together.
            Ok(output) => lines.extend(join_indexed_lines(&output)),
            Err(error) => lines.push(format!("failed: {error}")),
        }
    }

    Ok(lines)
}

/// Runs one of [`INFO_COMMANDS`].
fn run_info_command(
    device: &fastboot::FastbootDevice<'_>,
    command: &str,
) -> Result<Vec<String>, String> {
    match command {
        // `getvar all` answers with one INFO line per variable.
        "getvar all" => device.getvar_all(),
        // `oem <stuff>` answers with the lines the bootloader has to say.
        oem => device.oem_info(oem.trim_start_matches("oem ")),
    }
}

/// One part of a value the bootloader had to split: `(bootloader) key[2]: …`.
struct IndexedLine {
    /// `true` when the line carried the `(bootloader)` label, which the merged
    /// line keeps.
    prefixed: bool,
    /// The variable the part belongs to (`ro.build.fingerprint`).
    base: String,
    index: usize,
    value: String,
}

/// Puts the `key[0]`, `key[1]`, … lines of a reply back together.
///
/// The parts are joined in index order and the merged line takes the place of
/// the lowest index — a later part can arrive first, in which case the merged
/// line simply appears further down. Every other line is left as it was.
fn join_indexed_lines(lines: &[String]) -> Vec<String> {
    let parsed: Vec<Option<IndexedLine>> = lines
        .iter()
        .map(|line| parse_indexed_line(line))
        .collect();

    // Every part of every variable, and where its first one was written.
    let mut parts: HashMap<&str, Vec<(usize, String)>> = HashMap::new();
    let mut lowest: HashMap<&str, (usize, usize)> = HashMap::new();

    for (position, part) in parsed.iter().enumerate() {
        let Some(part) = part else {
            continue;
        };

        parts
            .entry(part.base.as_str())
            .or_default()
            .push((part.index, part.value.clone()));

        lowest
            .entry(part.base.as_str())
            .and_modify(|(index, place)| {
                if part.index < *index {
                    (*index, *place) = (part.index, position);
                }
            })
            .or_insert((part.index, position));
    }

    let mut joined = Vec::with_capacity(lines.len());

    for (position, part) in parsed.iter().enumerate() {
        let Some(part) = part else {
            joined.push(lines[position].clone());
            continue;
        };

        // Only the place of the lowest index carries the whole value; every
        // other part of it is in there already.
        if lowest[part.base.as_str()].1 != position {
            continue;
        }

        let mut values = parts[part.base.as_str()].clone();
        values.sort_by_key(|(index, _)| *index);

        let value: String = values.into_iter().map(|(_, value)| value).collect();
        let prefix = if part.prefixed { "(bootloader) " } else { "" };

        joined.push(format!("{prefix}{}: {value}", part.base).trim_end().to_string());
    }

    joined
}

/// Parses `(bootloader) key[2]: value`; `None` for a line that is not one of
/// the parts a split value is sent in.
fn parse_indexed_line(line: &str) -> Option<IndexedLine> {
    let body = line.trim_start();
    let (prefixed, body) = match body.strip_prefix("(bootloader)") {
        Some(rest) => (true, rest.trim_start()),
        None => (false, body),
    };

    let (key, value) = body.split_once(':')?;
    let (base, index) = split_indexed_key(key.trim())?;

    Some(IndexedLine {
        prefixed,
        base,
        index,
        value: value.trim().to_string(),
    })
}

/// How many characters of an IMEI stay visible: everything but its last
/// [`HIDDEN_IMEI_DIGITS`], which is where the serial number sits.
const HIDDEN_IMEI_DIGITS: usize = 7;

/// How many characters of a SIM identifier (`iccid`, `esimid`) stay visible.
const VISIBLE_SIM_ID_DIGITS: usize = 5;

/// How much of a sensitive value stays readable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Visible {
    /// Everything but the last `digits` characters (`12345678xxxxxxx`).
    AllButLast(usize),
    /// Only the first `digits` characters (`89014xxxx…`).
    First(usize),
}

/// The variables whose value is sensitive, and how much of it stays visible.
const SENSITIVE_LABELS: &[(&str, Visible)] = &[
    ("imei", Visible::AllButLast(HIDDEN_IMEI_DIGITS)),
    ("iccid", Visible::First(VISIBLE_SIM_ID_DIGITS)),
    ("esimid", Visible::First(VISIBLE_SIM_ID_DIGITS)),
];

/// The name of the variable a label reports, when it is one of
/// [`SENSITIVE_LABELS`].
///
/// A bootloader lists its features as `<name>/_system`, `<name>/_range`, … and
/// those are not variables of their own — `esim/_range: true` is a flag, not
/// a SIM identifier — so a label path is never sensitive. What does count is
/// the variable itself, with the slot or index some bootloaders glue to it
/// (`imei`, `imei2`, `imei_a`, `ro.imei`).
fn sensitive(label: &str) -> Option<Visible> {
    // The bootloader puts its own label in front of the variable name.
    let label = label.trim();
    let label = label.strip_prefix("(bootloader)").map_or(label, str::trim);
    let label = label.to_ascii_lowercase();

    if label.contains('/') {
        return None;
    }

    SENSITIVE_LABELS.iter().find_map(|(name, visible)| {
        // The last segment, so a dotted name (`ro.imei`) still counts.
        let variable = label.rsplit('.').next().unwrap_or(&label);
        let rest = variable.strip_prefix(name)?;

        let matches = rest.is_empty()
            || rest.starts_with(|character: char| {
                character.is_ascii_digit() || character == '_'
            });

        matches.then_some(*visible)
    })
}

/// Masks the sensitive values the lines report.
///
/// The SIM identifiers (IMEI, ICCID, ESMID) keep the part that tells them
/// apart and lose the rest: `(bootloader) imei: 123456789012345` becomes
/// `(bootloader) imei: 12345678xxxxxxx`, an ICCID keeps its first five
/// characters.
///
/// Only values behind one of [`SENSITIVE_LABELS`] are touched — a label is a
/// variable name, not a part of one — and only when the value is a plain
/// number: an empty value, a word (`unknown`, `true`) and one short enough to
/// be fully readable already are left as they are.
pub fn hide_sensitive(lines: &[String]) -> Vec<String> {
    lines.iter().map(|line| hide_value(line)).collect()
}

/// [`hide_sensitive`] for one line.
fn hide_value(line: &str) -> String {
    let Some((label, value)) = line.split_once(':') else {
        return line.to_owned();
    };

    let Some(visible) = sensitive(label) else {
        return line.to_owned();
    };

    // Keep the spacing the bootloader used between the label and the value.
    let leading = value.len() - value.trim_start().len();
    let indentation = &value[..leading];
    let value = value.trim();

    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return line.to_owned();
    }

    let characters: Vec<char> = value.chars().collect();

    let (keep, hide) = match visible {
        Visible::AllButLast(digits) => {
            if characters.len() <= digits {
                return line.to_owned();
            }

            (characters.len() - digits, digits)
        }
        Visible::First(digits) => {
            if characters.len() <= digits {
                return line.to_owned();
            }

            (digits, characters.len() - digits)
        }
    };

    let kept: String = characters[..keep].iter().collect();

    format!("{label}:{indentation}{kept}{}", "x".repeat(hide))
}

/// Reads `securestate`, `cid`, `product` and `ro.carrier` from one device.
///
/// Every variable is read on its own and best effort: a bootloader that does
/// not know one of them still reports the others. The carrier code is read
/// from `cid`, or from `ufs_cid` / `emmc_cid` when the bootloader only knows
/// those.
pub fn read_device_vars(serial: &str) -> Result<DeviceVars, String> {
    let device = fastboot::FastbootDevice::connect(serial)?;

    let read = |name: &str| -> Option<String> {
        let value = getvar_value(&device, name).ok()?;
        let value = value.trim();

        (!value.is_empty()).then(|| value.to_owned())
    };

    Ok(DeviceVars {
        securestate: read("securestate"),
        // Normalized so it can be compared with the CID of a firmware
        // package, which is shown in the same form.
        cid: read_cid(&read),
        product: read("product"),
        // Bootloaders answer the system property as `ro.carrier`; older ones
        // use the bare name (the same pair Fastboot Fill reads).
        carrier: read("ro.carrier").or_else(|| read("carrier")),
        // `yes` in fastbootd, `no` in the bootloader; not every bootloader
        // knows the variable.
        is_userspace: read("is-userspace"),
        // Unanswered on a device without A/B slots, and refused by some
        // bootloaders — either way there is no other slot to switch to.
        current_slot: read("current-slot"),
    })
}

/// Reads the factory-reset requirement variables from the device.
pub fn check_factory_reset(serial: &str) -> Result<FactoryResetCheck, String> {
    let device = fastboot::FastbootDevice::connect(serial)?;

    let secure_state = getvar_value(&device, "securestate")?;
    let fdr_allowed = getvar_value(&device, "fdr-allowed")?;
    // Best effort, and queried last: a bootloader that does not know
    // `frp-state` must not fail the whole check — an unreadable value just
    // warns (see `FactoryResetCheck::frp_protected`).
    let frp_state = getvar_value(&device, "frp-state").unwrap_or_default();

    Ok(FactoryResetCheck {
        secure_state,
        fdr_allowed,
        frp_state,
    })
}

/// Reads a single `getvar` value, keeping the INFO payload the bootloader
/// reports it in (see `FastbootDevice::getvar_lines`).
pub(crate) fn getvar_value(
    device: &fastboot::FastbootDevice,
    name: &str,
) -> Result<String, String> {
    let lines = device.getvar_lines(name)?;

    Ok(parse_getvar_value(name, &lines))
}

/// Whether a `getvar all` dump lists MediaTek's `lk` (Little Kernel)
/// bootloader partition.
///
/// Every MediaTek device has it (as `lk`, or `lk_a`/`lk_b` with A/B slots)
/// and no other platform uses that name, so it identifies a chipset the
/// variable checks could not.
fn has_mtk_bootloader_partition(lines: &[String]) -> bool {
    lines.iter().any(|line| {
        let line = line.strip_prefix("(bootloader)").unwrap_or(line).trim();

        let Some((key, value)) = line.split_once(':') else {
            return false;
        };

        if !matches!(
            key.trim().to_ascii_lowercase().as_str(),
            "partition-type" | "partition-size"
        ) {
            return false;
        }

        // `partition-type:lk_a: raw` / `partition-size:lk: 0x40000`
        let name = value
            .trim()
            .split(':')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let name = name
            .strip_suffix("_a")
            .or_else(|| name.strip_suffix("_b"))
            .unwrap_or(name.as_str());

        name == "lk"
    })
}

/// The chipset a connected device reports, inferred from its variables.
///
/// The guided tablet unlock uses this to tell Qualcomm and MediaTek tablets
/// apart, because their on-device unlock confirmations differ.
///
/// `getvar all` is tried first: the chipset variables it carries are the most
/// telling, and a MediaTek `lk` partition names the chipset when they do not.
/// A bootloader that does not implement `getvar all` at all is asked for the
/// chipset variables themselves instead, stopping at the first that names a
/// chipset.
pub(crate) fn platform_from_device(device: &fastboot::FastbootDevice<'_>) -> Option<Platform> {
    if let Ok(lines) = device.getvar_all() {
        // The dump holds every variable the bootloader knows, so the single
        // variables below would only repeat what it already reported.
        if let Some(platform) = detect_platform(&parse_getvar_all(&lines)) {
            return Some(platform);
        }

        return has_mtk_bootloader_partition(&lines).then_some(Platform::MediaTek);
    }

    for name in PLATFORM_VARIABLES {
        let Ok(value) = getvar_value(device, name) else {
            continue;
        };

        let variables = HashMap::from([((*name).to_string(), value)]);

        if let Some(platform) = detect_platform(&variables) {
            return Some(platform);
        }
    }

    None
}

/// Extracts a variable's value from the lines of a `getvar:<name>` reply,
/// dropping an optional `(bootloader)` prefix and the echoed `<name>:`
/// label (e.g. `(bootloader) securestate: flashing_unlocked`).
fn parse_getvar_value(name: &str, lines: &[String]) -> String {
    let text = lines.join("\n");
    let text = text.trim();

    let text = text
        .strip_prefix("(bootloader)")
        .map(str::trim_start)
        .unwrap_or(text);

    let label = format!("{}:", name.to_ascii_lowercase());
    let lower = text.to_ascii_lowercase();

    match lower.strip_prefix(&label) {
        // `to_ascii_lowercase` keeps the byte length, so the offset of the
        // value is the same in `text`.
        Some(rest) => text[text.len() - rest.len()..].trim().to_string(),
        None => text.to_string(),
    }
}

/// Performs a factory reset by erasing the `userdata` and `metadata`
/// partitions, destroying all of the phone's user data.
pub fn factory_reset(serial: &str) -> Result<(), String> {
    let device = fastboot::FastbootDevice::connect(serial)?;
    device.erase("userdata")?;
    device.erase("metadata")?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_the_parts_of_a_split_value() {
        let lines = vec![
            "(bootloader) ro.build.fingerprint[1]: cfox_g/arcfox_g:14".to_owned(),
            "(bootloader) serialno: ZY22ABC".to_owned(),
            "(bootloader) ro.build.fingerprint[0]: motorola/ar".to_owned(),
        ];

        // The merged line takes the place of the lowest index, so the parts of
        // `[1]` (which arrived first) are folded into it.
        assert_eq!(
            join_indexed_lines(&lines),
            vec![
                "(bootloader) serialno: ZY22ABC".to_owned(),
                "(bootloader) ro.build.fingerprint: motorola/arcfox_g/arcfox_g:14".to_owned(),
            ]
        );

        // Lines without an index are untouched, and a lone part is still
        // merged (with its index dropped).
        assert_eq!(
            join_indexed_lines(&[
                "(bootloader) baseband[0]: M8635_DE50".to_owned(),
                "no label at all".to_owned(),
                "(bootloader) imei: 123456789012345".to_owned(),
            ]),
            vec![
                "(bootloader) baseband: M8635_DE50".to_owned(),
                "no label at all".to_owned(),
                "(bootloader) imei: 123456789012345".to_owned(),
            ]
        );
    }

    #[test]
    fn hides_the_last_seven_imei_digits() {
        let lines = vec![
            "(bootloader) imei: 123456789012345".to_owned(),
            "(bootloader) imei2:".to_owned(),
            "(bootloader) serialno: ZY22ABC".to_owned(),
            "a line without a label".to_owned(),
        ];

        assert_eq!(
            hide_sensitive(&lines),
            vec![
                "(bootloader) imei: 12345678xxxxxxx".to_owned(),
                // An empty value has nothing to hide, and neither has a line
                // that does not name a sensitive value.
                "(bootloader) imei2:".to_owned(),
                "(bootloader) serialno: ZY22ABC".to_owned(),
                "a line without a label".to_owned(),
            ]
        );
    }

    #[test]
    fn keeps_five_digits_of_the_sim_identifiers() {
        let lines = vec![
            "(bootloader) iccid: 89014103211118510720".to_owned(),
            "(bootloader) esimid: 89000000000000000012".to_owned(),
            // Short enough to be shown as it is.
            "(bootloader) iccid: 89014".to_owned(),
            "(bootloader) ro.carrier: retus".to_owned(),
        ];

        assert_eq!(
            hide_sensitive(&lines),
            vec![
                "(bootloader) iccid: 89014xxxxxxxxxxxxxxx".to_owned(),
                "(bootloader) esimid: 89000xxxxxxxxxxxxxxx".to_owned(),
                "(bootloader) iccid: 89014".to_owned(),
                "(bootloader) ro.carrier: retus".to_owned(),
            ]
        );
    }

    #[test]
    fn leaves_the_feature_flags_and_words_alone() {
        // The bootloader lists its features as `<name>/_system`, `<name>/_range`
        // … — those are flags, not identifiers — and a value that is not a
        // number cannot be an identifier either.
        let lines = vec![
            "(bootloader) esim/_range: true".to_owned(),
            "(bootloader) esim/_system: ro.vendor.hw.esim".to_owned(),
            "(bootloader) esimid/_auto: default=true".to_owned(),
            "(bootloader) esim: true".to_owned(),
            "(bootloader) ecompass/_system: ro.vendor.hw.ecompass".to_owned(),
            "(bootloader) imei: unknown".to_owned(),
            "(bootloader) imeis: 123456789012345".to_owned(),
        ];

        assert_eq!(hide_sensitive(&lines), lines);

        // The variable itself, with a slot or an index glued to it, is masked.
        assert_eq!(sensitive("imei2"), Some(Visible::AllButLast(7)));
        assert_eq!(sensitive("imei_a"), Some(Visible::AllButLast(7)));
        assert_eq!(sensitive("ro.imei"), Some(Visible::AllButLast(7)));
        assert_eq!(sensitive("esimid"), Some(Visible::First(5)));
        assert_eq!(sensitive("esim/_range"), None);
        assert_eq!(sensitive("esimid/_auto"), None);
    }

    #[test]
    fn keeps_the_spacing_of_a_short_imei() {
        assert_eq!(
            hide_value("(bootloader) imei:  12345678"),
            "(bootloader) imei:  1xxxxxxx"
        );
        // Shorter than the mask: nothing to hide.
        assert_eq!(
            hide_value("(bootloader) imei:  1234567"),
            "(bootloader) imei:  1234567"
        );
    }

    /// A scripted bootloader: `replies` maps a command to its answer, and
    /// every command sent is recorded.
    fn scripted(
        replies: Vec<(&'static str, Result<Vec<String>, String>)>,
    ) -> (
        impl Fn(&str) -> Result<Vec<String>, String>,
        std::rc::Rc<std::cell::RefCell<Vec<String>>>,
    ) {
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = sent.clone();
        let replies = std::cell::RefCell::new(replies);
        let run = move |command: &str| {
            log.borrow_mut().push(command.to_string());
            let mut replies = replies.borrow_mut();
            let at = replies
                .iter()
                .position(|(c, _)| command.starts_with(c))
                .unwrap_or_else(|| panic!("unexpected command {command}"));
            replies.remove(at).1
        };
        (run, sent)
    }

    #[test]
    fn custom_os_unlock_runs_the_three_step_sequence() {
        let (run, sent) = scripted(vec![
            ("custom_os_unlock", Err("FAILED (remote: 'agree first')".into())),
            ("custom_os_lock_agree", Ok(vec![])),
            ("custom_os_unlock", Ok(vec!["Bootloader unlock success".into()])),
        ]);
        assert_eq!(
            unlock_with_fallback(run, "KEY", None),
            Ok("Bootloader unlock success".to_string())
        );
        assert_eq!(
            *sent.borrow(),
            [
                "custom_os_unlock KEY",
                "custom_os_lock_agree_to_limited_liability_clause",
                "custom_os_unlock KEY",
            ]
        );
    }

    #[test]
    fn falls_back_to_classic_unlock_when_custom_os_is_unsupported() {
        let (run, sent) = scripted(vec![
            ("custom_os_unlock", Err("unknown command".into())),
            ("custom_os_lock_agree", Err("unknown command".into())),
            ("unlock KEY", Ok(vec!["Bootloader unlock success".into()])),
        ]);
        assert_eq!(
            unlock_with_fallback(run, "KEY", None),
            Ok("Bootloader unlock success".to_string())
        );
        assert_eq!(sent.borrow().last().unwrap(), "unlock KEY");
    }

    #[test]
    fn declined_custom_os_unlock_is_not_retried_the_old_way() {
        let (run, sent) = scripted(vec![
            ("custom_os_unlock", Err(String::new())),
            ("custom_os_lock_agree", Ok(vec![])),
            ("custom_os_unlock", Err(String::new())),
        ]);
        assert_eq!(
            unlock_with_fallback(run, "KEY", None),
            Err(UnlockFailure::Cancelled)
        );
        assert_eq!(sent.borrow().len(), 3);
    }

    #[test]
    fn custom_os_unlock_stops_on_a_definite_blocker() {
        let (run, sent) = scripted(vec![(
            "custom_os_unlock",
            Err("FAILED | Check 'OEM unlocking' in Android Settings > Developer".into()),
        )]);
        assert_eq!(
            unlock_with_fallback(run, "KEY", None),
            Err(UnlockFailure::OemUnlockingDisabled)
        );
        assert_eq!(sent.borrow().len(), 1);
    }
    #[test]
    fn classifies_oem_unlock_disabled_failure() {
        let message =
            "Check 'OEM unlocking' in Android Settings > Developer | Options";
        assert_eq!(
            classify_unlock_failure(message),
            UnlockFailure::OemUnlockingDisabled
        );
    }

    #[test]
    fn classifies_mtk_allow_oem_unlock_disabled() {
        let message =
            "Check 'Allow OEM Unlock' in Android Settings > Developer | Options";
        assert_eq!(
            classify_unlock_failure(message),
            UnlockFailure::OemUnlockingDisabled
        );
        // MediaTek answers OKAY while only reminding the user: the success
        // reply path must still be treated as blocked, not as unlocked.
        assert_eq!(
            unlock_reply(message.to_string(), Some(crate::firmware::Platform::MediaTek)),
            Err(UnlockFailure::OemUnlockingDisabled)
        );
    }

    #[test]
    fn confirmed_unlock_reply_is_success() {
        // A confirmed unlock carries an extra message before the OKAY.
        assert_eq!(
            unlock_reply(
                "Bootloader unlock success".to_string(),
                Some(crate::firmware::Platform::MediaTek)
            ),
            Ok("Bootloader unlock success".to_string())
        );
    }

    #[test]
    fn empty_okay_depends_on_platform() {
        // MediaTek answers a bare OKAY (no message) when the user declines
        // the prompt or it times out — that is NOT an unlock.
        assert_eq!(
            unlock_reply(String::new(), Some(crate::firmware::Platform::MediaTek)),
            Err(UnlockFailure::Cancelled)
        );
        // Qualcomm FAILs on decline/timeout instead, so an empty OKAY there
        // is a genuine success.
        assert_eq!(
            unlock_reply(String::new(), Some(crate::firmware::Platform::Qualcomm)),
            Ok(String::new())
        );
        // Unknown platform falls back to treating an empty OKAY as success.
        assert_eq!(unlock_reply(String::new(), None), Ok(String::new()));
    }

    #[test]
    fn mtk_wrong_key_okay_reply_is_rejected() {
        assert_eq!(
            unlock_reply(
                "Code validation failure.".to_string(),
                Some(crate::firmware::Platform::MediaTek)
            ),
            Err(UnlockFailure::WrongKey)
        );
    }

    #[test]
    fn classifies_wrong_key_failure() {
        let message = "Code validation failure";
        assert_eq!(classify_unlock_failure(message), UnlockFailure::WrongKey);
    }

    #[test]
    fn classifies_cancelled_failure_when_empty() {
        assert_eq!(classify_unlock_failure(""), UnlockFailure::Cancelled);
    }

    #[test]
    fn classifies_other_unlock_failure() {
        let message = "FAILED (remote: 'bad key')";
        assert_eq!(
            classify_unlock_failure(message),
            UnlockFailure::Other(message.to_string())
        );
    }

    #[test]
    fn classifies_already_unlocked() {
        // Qualcomm reports an already-unlocked phone as a FAILED packet.
        assert_eq!(
            classify_unlock_failure("FAILED (remote: 'Already Unlocked')"),
            UnlockFailure::AlreadyUnlocked
        );
        assert_eq!(
            classify_unlock_failure("already unlocked"),
            UnlockFailure::AlreadyUnlocked
        );
        // A bare message without the keyword still lands in Other.
        assert_eq!(
            classify_unlock_failure("FAILED (remote: 'oops')"),
            UnlockFailure::Other("FAILED (remote: 'oops')".to_string())
        );
        // An OKAY that reports the phone is already unlocked is handled too.
        assert_eq!(
            unlock_reply(
                "Already Unlocked".to_string(),
                Some(crate::firmware::Platform::MediaTek)
            ),
            Err(UnlockFailure::AlreadyUnlocked)
        );
    }

    #[test]
    fn strips_unlock_data_label_from_single_line() {
        let line = "Unlock data:3A95915042649321#5A5932324B525834524B006D6F746F726F6C0000#8226946C1000ED2C2C9D9A3A981F063D80A30825CA264A20E51C1EDCC25BD0C4#10CAE512002750E10000000000000000";
        let parsed = parse_unlock_data(&[line.to_string()]).unwrap();

        assert_eq!(parsed, line.strip_prefix("Unlock data:").unwrap());
        assert!(!parsed.contains("Unlock data:"));
    }

    #[test]
    fn concatenates_unprefixed_unlock_data_chunks() {
        let chunks = [
            "0A40040192024205#4C4D3556313230",
            "30373731363031303332323239#BD00",
            "8A672BA4746C2CE02328A2AC0C39F95",
            "1A3E5#1F53280002000000000000000",
            "0000000",
        ];
        let lines: Vec<String> = chunks.iter().map(|s| s.to_string()).collect();

        assert_eq!(parse_unlock_data(&lines).unwrap(), chunks.concat());
    }

    #[test]
    fn rejects_failed_unlock_data_notice() {
        let lines = ["Failed to get unlock data.".to_string()];
        let error = parse_unlock_data(&lines).unwrap_err();

        assert!(error.contains("Failed to get unlock data"));
    }

    #[test]
    fn rejects_empty_unlock_data() {
        let lines = ["".to_string()];
        assert!(parse_unlock_data(&lines).is_err());
    }

    #[test]
    fn parses_getvar_all_lines() {
        let variables = parse_getvar_all(&[
            "(bootloader) version: 0.5".to_string(),
            "(bootloader) serialno: ZY22ABC".to_string(),
            "(bootloader) sku: XT2201-2".to_string(),
            "(bootloader) ro.build.fingerprint[0]: motorola/x/x:11/A/x:user".to_string(),
            "(bootloader) ro.build.fingerprint[1]: /release-keys".to_string(),
        ]);

        assert_eq!(variables.get("version").map(String::as_str), Some("0.5"));
        assert_eq!(
            variables.get("serialno").map(String::as_str),
            Some("ZY22ABC")
        );
        assert_eq!(variables.get("sku").map(String::as_str), Some("XT2201-2"));
        assert_eq!(
            variables.get("ro.build.fingerprint").map(String::as_str),
            Some("motorola/x/x:11/A/x:user/release-keys")
        );
    }

    #[test]
    fn joins_out_of_order_parts_by_index() {
        let variables = parse_getvar_all(&[
            "(bootloader) version-baseband[1]: T1_NADSDS_CUST".to_string(),
            "(bootloader) version-baseband[0]: M8635_DE50 ARCFOX_PV".to_string(),
        ]);

        assert_eq!(
            variables.get("version-baseband").map(String::as_str),
            Some("M8635_DE50 ARCFOX_PVT1_NADSDS_CUST")
        );
    }

    #[test]
    fn derives_fsg_version_from_baseband() {
        assert_eq!(
            fsg_from_baseband("M8635_DE50_31.2496.01.60.98R ARCFOX_PVT1_NADSDS_CUST"),
            "ARCFOX_PVT1_NADSDS_CUST"
        );
        assert_eq!(fsg_from_baseband(""), "");
    }

    #[test]
    fn detects_qualcomm_platform() {
        let variables = parse_getvar_all(&["(bootloader) cpu: SM_PALAWAN 1.0".to_string()]);

        assert_eq!(detect_platform(&variables), Some(Platform::Qualcomm));
    }

    #[test]
    fn detects_mediatek_platform() {
        let variables = parse_getvar_all(&["(bootloader) cpu: MT6833".to_string()]);

        assert_eq!(detect_platform(&variables), Some(Platform::MediaTek));
    }

    #[test]
    fn leaves_platform_unknown_without_hints() {
        let variables = parse_getvar_all(&["(bootloader) cpu: UNKNOWN 1.0".to_string()]);

        assert_eq!(detect_platform(&variables), None);
    }

    #[test]
    fn detects_the_platform_from_any_chipset_variable() {
        // Bootloaders name the chipset in different variables; every one of
        // them is a hint (a tablet that reports no `cpu` still answers with
        // its hardware).
        for line in [
            "(bootloader) ro.hardware: mt6789",
            "(bootloader) ro.board.platform: mt6833",
            "(bootloader) chipset: MediaTek MT6833",
            "(bootloader) soc: MTK6789",
        ] {
            let variables = parse_getvar_all(&[line.to_string()]);
            assert_eq!(
                detect_platform(&variables),
                Some(Platform::MediaTek),
                "{line}"
            );
        }

        for line in [
            "(bootloader) ro.hardware: qcom",
            "(bootloader) ro.boot.hardware: Qualcomm Snapdragon 8 Gen 2",
            "(bootloader) platform: msm8996",
        ] {
            let variables = parse_getvar_all(&[line.to_string()]);
            assert_eq!(
                detect_platform(&variables),
                Some(Platform::Qualcomm),
                "{line}"
            );
        }
    }

    #[test]
    fn an_lk_partition_identifies_a_mediatek_device() {
        // MediaTek's Little Kernel partition is listed in `getvar all` even on
        // a bootloader that names no chipset variable at all.
        for line in [
            "(bootloader) partition-type:lk: raw",
            "(bootloader) partition-type:lk_a: raw",
            "(bootloader) partition-size:lk_b: 0x40000",
            "(bootloader) partition-type:LK: raw",
        ] {
            assert!(has_mtk_bootloader_partition(&[line.to_string()]), "{line}");
        }

        for line in [
            "(bootloader) partition-type:boot_a: raw",
            "(bootloader) partition-size:super: 0x40000000",
            "(bootloader) partition-type:lkbackup: raw",
            "(bootloader) partition-type:lk2: raw",
            "(bootloader) cpu: SM_PALAWAN 1.0",
        ] {
            assert!(!has_mtk_bootloader_partition(&[line.to_string()]), "{line}");
        }
    }

    #[test]
    fn parses_dualsim_from_oem_output() {
        // Dual-SIM device, exactly as `fastboot oem hw dualsim` reports it.
        assert_eq!(
            parse_dualsim(&["dualsim: true".to_string()]),
            Some(2)
        );
        // Single-SIM device.
        assert_eq!(
            parse_dualsim(&["dualsim: false".to_string()]),
            Some(1)
        );
        // Case-insensitive.
        assert_eq!(parse_dualsim(&["DualSIM: TRUE".to_string()]), Some(2));
        // Numeric fallback for bootloaders that report a count.
        assert_eq!(parse_dualsim(&["1".to_string()]), Some(1));
        assert_eq!(parse_dualsim(&["2".to_string()]), Some(2));
        assert_eq!(parse_dualsim(&["dualsim: 0x2".to_string()]), Some(2));
        // Unrecognized output leaves the count unknown.
        assert_eq!(parse_dualsim(&["dualsim: 0".to_string()]), None);
        assert_eq!(parse_dualsim(&["unknown".to_string()]), None);
        assert_eq!(parse_dualsim(&[]), None);
    }

    #[test]
    fn identifies_motorola_devices() {
        let moto = parse_getvar_all(&[
            "(bootloader) cid: 0x000B".to_string(),
            "(bootloader) version-bootloader[0]: MBM-3.1-cybert-bc5896-".to_string(),
        ]);

        assert!(is_motorola(&moto));
    }

    #[test]
    fn identifies_motorola_devices_by_storage_cid() {
        // Bootloaders that do not answer `cid` report the carrier code under
        // the name of the storage instead.
        let ufs = parse_getvar_all(&["(bootloader) ufs_cid: 0x0032".to_string()]);
        assert!(is_motorola(&ufs));
        assert_eq!(read_cid_value(&ufs).as_deref(), Some("0x0032"));

        let emmc = parse_getvar_all(&["(bootloader) emmc_cid: 0x000B".to_string()]);
        assert!(is_motorola(&emmc));
        assert_eq!(read_cid_value(&emmc).as_deref(), Some("0x000B"));

        // The usual name wins when the bootloader answers more than one.
        let both = parse_getvar_all(&[
            "(bootloader) cid: 0x0032".to_string(),
            "(bootloader) ufs_cid: 0x000B".to_string(),
        ]);
        assert_eq!(read_cid_value(&both).as_deref(), Some("0x0032"));

        // An empty value is not an identity.
        let empty = parse_getvar_all(&[
            "(bootloader) cid:".to_string(),
            "(bootloader) ufs_cid:  ".to_string(),
        ]);
        assert_eq!(read_cid_value(&empty), None);
        assert!(!is_motorola(&empty));
    }

    #[test]
    fn rejects_non_motorola_devices() {
        let non_moto = parse_getvar_all(&[
            "(bootloader) version-bootloader:".to_string(),
            "(bootloader) variant:SM_ UFS".to_string(),
        ]);

        assert!(!is_motorola(&non_moto));
    }

    #[test]
    fn device_labels_show_model_and_codename() {
        let device = |model: &str, codename: &str| DeviceEntry {
            serial: "ZY22KRX4RK".to_string(),
            model: model.to_string(),
            codename: codename.to_string(),
        };

        assert_eq!(
            device("XT2451-2", "arcfox").label(),
            "ZY22KRX4RK (XT2451-2, arcfox)"
        );
        // Missing variables fall back to the parts that are available.
        assert_eq!(device("XT2451-2", "").label(), "ZY22KRX4RK (XT2451-2)");
        assert_eq!(device("", "arcfox").label(), "ZY22KRX4RK (arcfox)");
        assert_eq!(device("", "").label(), "ZY22KRX4RK");
        // A codename that repeats the model code is not printed twice.
        assert_eq!(device("arcfox", "arcfox").label(), "ZY22KRX4RK (arcfox)");
    }

    #[test]
    fn parses_getvar_value_lines() {
        // Bootloaders echo `key: value` in an INFO line, prefixed with
        // `(bootloader)`.
        assert_eq!(
            parse_getvar_value(
                "is-userspace",
                &["(bootloader) is-userspace: no".to_string()]
            ),
            "no"
        );
        assert_eq!(
            parse_getvar_value("securestate", &["securestate: flashing_unlocked".to_string()]),
            "flashing_unlocked"
        );
        // Some bootloaders return the bare value (no `key:` label).
        assert_eq!(
            parse_getvar_value("fdr-allowed", &["yes".to_string()]),
            "yes"
        );
        // A multi-line reply is joined; a missing variable yields nothing.
        assert_eq!(
            parse_getvar_value("is-userspace", &["no".to_string(), "extra".to_string()]),
            "no\nextra"
        );
        assert_eq!(parse_getvar_value("securestate", &[]), "");
    }

    #[test]
    fn parses_the_four_secure_states() {
        assert_eq!(SecureState::parse("oem_locked"), Some(SecureState::Locked));
        assert_eq!(
            SecureState::parse("flashing_unlocked"),
            Some(SecureState::Unlocked)
        );
        assert_eq!(
            SecureState::parse("flashing_locked"),
            Some(SecureState::Relocked)
        );
        assert_eq!(
            SecureState::parse("engineering"),
            Some(SecureState::Engineering)
        );

        // Case and padding do not matter, but the states must match exactly —
        // note `oem_locked` and `flashing_unlocked` both contain "locked".
        assert_eq!(SecureState::parse(" OEM_LOCKED "), Some(SecureState::Locked));
        assert_eq!(SecureState::parse("locked"), None);
        assert_eq!(SecureState::parse(""), None);

        // Only the engineering state ignores the CID.
        assert!(SecureState::Engineering.ignores_cid());
        assert!(!SecureState::Unlocked.ignores_cid());
        assert!(!SecureState::Relocked.ignores_cid());
        assert!(!SecureState::Locked.ignores_cid());
    }

    #[test]
    fn only_flashing_locked_blocks_the_factory_reset() {
        // A Motorola bootloader reports one of four unlock states, and only
        // `flashing_locked` refuses a factory data reset. `oem_locked` and
        // `flashing_unlocked` both *contain* the substring `locked`, so the
        // value must be matched exactly.
        assert!(is_flashing_locked("flashing_locked"));
        assert!(is_flashing_locked(" FLASHING_LOCKED "));
        assert!(!is_flashing_locked("oem_locked"));
        assert!(!is_flashing_locked("flashing_unlocked"));
        assert!(!is_flashing_locked("engineering"));
        // An unreadable answer is not treated as the blocking state.
        assert!(!is_flashing_locked(""));
    }

    #[test]
    fn factory_reset_requirements_block_the_reset() {
        let check = |secure_state: &str, fdr_allowed: &str| {
            FactoryResetCheck {
                secure_state: secure_state.to_string(),
                fdr_allowed: fdr_allowed.to_string(),
                frp_state: String::new(),
            }
            .blocker()
        };

        // Both requirements met: every unlock state except `flashing_locked`
        // allows the reset.
        for secure_state in ["oem_locked", "flashing_unlocked", "engineering"] {
            assert_eq!(check(secure_state, "yes"), None, "{secure_state}");
        }
        // The one unlock state that refuses the reset, reported before the
        // FDR answer.
        assert_eq!(
            check("flashing_locked", "yes"),
            Some(FactoryResetBlocker::Locked)
        );
        assert_eq!(
            check("flashing_locked", "no"),
            Some(FactoryResetBlocker::Locked)
        );
        // The bootloader refuses the factory data reset; an empty or
        // unrecognized answer counts as refusing too.
        assert_eq!(
            check("flashing_unlocked", "no"),
            Some(FactoryResetBlocker::FdrNotAllowed)
        );
        assert_eq!(
            check("oem_locked", ""),
            Some(FactoryResetBlocker::FdrNotAllowed)
        );
    }

    #[test]
    fn frp_protection_is_read_from_the_state_code() {
        let armed = |frp_state: &str| {
            FactoryResetCheck {
                secure_state: "flashing_unlocked".to_string(),
                fdr_allowed: "yes".to_string(),
                frp_state: frp_state.to_string(),
            }
            .frp_protected()
        };

        // Only code 0 means nothing is armed.
        assert!(!armed("no protection (0)"));
        assert!(!armed(" no protection (0) "));
        assert!(!armed("0"));
        // A phone with a Google account signed in reports a non-zero code —
        // the "no protection" wording is boilerplate.
        assert!(armed("no protection (272)"));
        assert!(armed("1"));
        // A missing or unreadable answer warns instead of passing silently.
        assert!(armed(""));
        assert!(armed("unknown"));
    }
}
