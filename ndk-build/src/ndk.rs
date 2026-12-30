use crate::error::NdkError;
use crate::target::Target;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The default password used when creating the default `debug.keystore` via
/// [`Ndk::debug_key`]
pub const DEFAULT_DEV_KEYSTORE_PASSWORD: &str = "android";

/// Default target SDK platform, as currently [required by Google Play].
///
/// [required by Google Play]: https://developer.android.com/distribute/best-practices/develop/target-sdk
pub const DEFAULT_TARGET_PLATFORM: u32 = 36;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Ndk {
    sdk_path: PathBuf,
    user_home: PathBuf,
    ndk_path: PathBuf,
    build_tools_version: String,
    version: (u32, u32, u32),
    max_native_api_level: u32,
    /// API levels of installed SDK platforms, sorted ascending
    platforms: Vec<u32>,
    /// Every installed SDK platform directory, keyed by API level
    platform_dirs: BTreeMap<u32, PathBuf>,
}

/// Parses the API level and minor version from an SDK platform directory name like
/// `android-36` or `android-36.1`.  Returns [`None`] for anything else, such as SDK
/// extensions (`android-36-ext19`) and previews (`android-Baklava`).
fn parse_platform_dir_name(name: &str) -> Option<(u32, u32)> {
    let version = name.strip_prefix("android-")?;
    let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// Collects all SDK platforms in `platforms_dir`, keyed by API level.  The highest minor
/// version is used for every API level, as it contains the newest `android.jar`.
fn parse_platform_dirs(platforms_dir: &Path) -> Result<BTreeMap<u32, PathBuf>, NdkError> {
    let by_version = std::fs::read_dir(platforms_dir)
        .or(Err(NdkError::PathNotFound(platforms_dir.to_owned())))?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| {
            let version = parse_platform_dir_name(entry.file_name().to_str()?)?;
            Some((version, entry.path()))
        })
        .collect::<BTreeMap<_, _>>();

    // Sorted ascending, so the highest minor version of every API level is inserted last
    Ok(by_version
        .into_iter()
        .map(|((level, _minor), path)| (level, path))
        .collect())
}

impl Ndk {
    pub fn from_env() -> Result<Self, NdkError> {
        let sdk_path = {
            let sdk_path = std::env::var("ANDROID_SDK_ROOT").ok();
            if sdk_path.is_some() {
                eprintln!(
                    "Warning: Environment variable ANDROID_SDK_ROOT is deprecated \
                    (https://developer.android.com/studio/command-line/variables#envar). \
                    It will be used until it is unset and replaced by ANDROID_HOME."
                );
            }

            PathBuf::from(
                sdk_path
                    .or_else(|| std::env::var("ANDROID_HOME").ok())
                    .ok_or(NdkError::SdkNotFound)?,
            )
        };

        let user_home = {
            let user_home = std::env::var("ANDROID_SDK_HOME")
                .map(PathBuf::from)
                // Unlike ANDROID_USER_HOME, ANDROID_SDK_HOME points to the _parent_ directory of .android:
                // https://developer.android.com/studio/command-line/variables#envar
                .map(|home| home.join(".android"))
                .ok();

            if user_home.is_some() {
                eprintln!(
                    "Warning: Environment variable ANDROID_SDK_HOME is deprecated \
                    (https://developer.android.com/studio/command-line/variables#envar). \
                    It will be used until it is unset and replaced by ANDROID_USER_HOME."
                );
            }

            // Default to $HOME/.android
            user_home
                .or_else(|| std::env::var("ANDROID_USER_HOME").map(PathBuf::from).ok())
                .or_else(|| dirs::home_dir().map(|home| home.join(".android")))
                .ok_or_else(|| NdkError::PathNotFound(PathBuf::from("$HOME")))?
        };

        let ndk_path = {
            let ndk_path = std::env::var("ANDROID_NDK_ROOT")
                .ok()
                .or_else(|| std::env::var("ANDROID_NDK_PATH").ok())
                .or_else(|| std::env::var("ANDROID_NDK_HOME").ok())
                .or_else(|| std::env::var("NDK_HOME").ok());

            // default ndk installation path
            if ndk_path.is_none() && sdk_path.join("ndk-bundle").exists() {
                sdk_path.join("ndk-bundle")
            } else {
                PathBuf::from(ndk_path.ok_or(NdkError::NdkNotFound)?)
            }
        };

        let build_tools_dir = sdk_path.join("build-tools");
        let build_tools_version = std::fs::read_dir(&build_tools_dir)
            .or(Err(NdkError::PathNotFound(build_tools_dir)))?
            .filter_map(|path| path.ok())
            .filter(|path| path.path().is_dir())
            .filter_map(|path| path.file_name().into_string().ok())
            .filter(|name| name.chars().next().unwrap().is_ascii_digit())
            .max()
            .ok_or(NdkError::BuildToolsNotFound)?;

        let build_tag = std::fs::read_to_string(ndk_path.join("source.properties"))
            .expect("Failed to read source.properties");

        let version = build_tag
            .split('\n')
            .find_map(|line| {
                let (key, value) = line
                    .split_once(" = ")
                    .expect("Failed to parse `key = value` from source.properties");
                if key == "Pkg.Revision" {
                    let mut p = value.split('.');
                    let major = p.next().unwrap().parse().expect("Parse major field");
                    let minor = p.next().unwrap().parse().expect("Parse minor field");
                    let build = p.next().unwrap();
                    // Can have an optional `XXX-beta1`
                    let build = build.split_once('-').map_or(build, |(build, _beta)| build);
                    Some((
                        major,
                        minor,
                        build.parse().expect("Failed to parse build field"),
                    ))
                } else {
                    None
                }
            })
            .expect("No `Pkg.Revision` in source.properties");

        let max_native_api_level =
            std::fs::read_to_string(ndk_path.join("build/core/platforms.mk"))?
                .lines()
                .find_map(|line| line.strip_prefix("NDK_MAX_PLATFORM_LEVEL := "))
                .expect("No `NDK_MAX_PLATFORM_LEVEL` in platforms.mk")
                .parse()
                .expect("Failed to parse `NDK_MAX_PLATFORM_LEVEL` from platforms.mk");

        let platform_dirs = parse_platform_dirs(&sdk_path.join("platforms"))?;
        if platform_dirs.is_empty() {
            return Err(NdkError::NoPlatformFound);
        }

        Ok(Self {
            sdk_path,
            user_home,
            ndk_path,
            build_tools_version,
            version,
            max_native_api_level,
            platforms: platform_dirs.keys().copied().collect(),
            platform_dirs,
        })
    }

    pub fn sdk(&self) -> &Path {
        &self.sdk_path
    }

    pub fn ndk(&self) -> &Path {
        &self.ndk_path
    }

    pub fn build_tools_version(&self) -> &str {
        &self.build_tools_version
    }

    // WARNING: NDK build tags don't need to be sequential.  For example the build tag of NDK r27d
    // `27.3.13750724` is ahead of the first r28 release at `28.0.1243356`.
    pub fn version(&self) -> (u32, u32, u32) {
        self.version
    }

    /// Highest API level supported by the NDK, i.e. the upper limit for `min_sdk_version`
    pub fn max_native_api_level(&self) -> u32 {
        self.max_native_api_level
    }

    /// API levels of all installed SDK platforms, sorted ascending.  These are not limited to
    /// the native API levels supported by the NDK.
    pub fn platforms(&self) -> &[u32] {
        &self.platforms
    }

    pub fn build_tool(&self, tool: &str) -> Result<Command, NdkError> {
        let path = self
            .sdk_path
            .join("build-tools")
            .join(&self.build_tools_version)
            .join(tool);
        if !path.exists() {
            return Err(NdkError::CmdNotFound(tool.to_string()));
        }
        Ok(Command::new(dunce::canonicalize(path)?))
    }

    pub fn platform_tool_path(&self, tool: &str) -> Result<PathBuf, NdkError> {
        let path = self.sdk_path.join("platform-tools").join(tool);
        if !path.exists() {
            return Err(NdkError::CmdNotFound(tool.to_string()));
        }
        Ok(dunce::canonicalize(path)?)
    }

    pub fn adb_path(&self) -> Result<PathBuf, NdkError> {
        self.platform_tool_path(bin!("adb"))
    }

    pub fn platform_tool(&self, tool: &str) -> Result<Command, NdkError> {
        Ok(Command::new(self.platform_tool_path(tool)?))
    }

    pub fn highest_supported_platform(&self) -> u32 {
        self.platforms().iter().max().cloned().unwrap()
    }

    /// Returns the highest installed platform up to [`DEFAULT_TARGET_PLATFORM`].  Still returns
    /// [`DEFAULT_TARGET_PLATFORM`] if only newer platforms are installed, as targeting those opts
    /// in to behaviour changes and should be explicit.
    pub fn default_target_platform(&self) -> u32 {
        self.platforms
            .iter()
            .copied()
            .filter(|&level| level <= DEFAULT_TARGET_PLATFORM)
            .max()
            .unwrap_or(DEFAULT_TARGET_PLATFORM)
    }

    /// Returns the installed SDK platform directory for API level `platform`, which may
    /// have a minor version suffix such as `android-36.1`.
    pub fn platform_dir(&self, platform: u32) -> Result<PathBuf, NdkError> {
        self.platform_dirs
            .get(&platform)
            .cloned()
            .ok_or(NdkError::PlatformNotFound(platform))
    }

    pub fn android_jar(&self, platform: u32) -> Result<PathBuf, NdkError> {
        let android_jar = self.platform_dir(platform)?.join("android.jar");
        if !android_jar.exists() {
            return Err(NdkError::PathNotFound(android_jar));
        }
        Ok(android_jar)
    }

    fn host_arch() -> Result<&'static str, NdkError> {
        let host_os = std::env::var("HOST").ok();
        let host_contains = |s| host_os.as_ref().map(|h| h.contains(s)).unwrap_or(false);

        Ok(if host_contains("linux") {
            "linux"
        } else if host_contains("macos") {
            "darwin"
        } else if host_contains("windows") {
            "windows"
        } else if host_contains("android") {
            "android"
        } else if cfg!(target_os = "linux") {
            "linux"
        } else if cfg!(target_os = "macos") {
            "darwin"
        } else if cfg!(target_os = "windows") {
            "windows"
        } else if cfg!(target_os = "android") {
            "android"
        } else {
            return match host_os {
                Some(host_os) => Err(NdkError::UnsupportedHost(host_os)),
                _ => Err(NdkError::UnsupportedTarget),
            };
        })
    }

    pub fn toolchain_dir(&self) -> Result<PathBuf, NdkError> {
        let arch = Self::host_arch()?;
        let mut toolchain_dir = self
            .ndk_path
            .join("toolchains")
            .join("llvm")
            .join("prebuilt")
            .join(format!("{arch}-x86_64"));
        if !toolchain_dir.exists() {
            toolchain_dir.set_file_name(arch);
        }
        if !toolchain_dir.exists() {
            return Err(NdkError::PathNotFound(toolchain_dir));
        }
        Ok(toolchain_dir)
    }

    pub fn clang(&self) -> Result<(PathBuf, PathBuf), NdkError> {
        let ext = if cfg!(target_os = "windows") {
            "exe"
        } else {
            ""
        };

        let bin_path = self.toolchain_dir()?.join("bin");

        let clang = bin_path.join("clang").with_extension(ext);
        if !clang.exists() {
            return Err(NdkError::PathNotFound(clang));
        }

        let clang_pp = bin_path.join("clang++").with_extension(ext);
        if !clang_pp.exists() {
            return Err(NdkError::PathNotFound(clang_pp));
        }

        Ok((clang, clang_pp))
    }

    pub fn toolchain_bin(&self, name: &str, target: Target) -> Result<PathBuf, NdkError> {
        let ext = if cfg!(target_os = "windows") {
            ".exe"
        } else {
            ""
        };

        let toolchain_path = self.toolchain_dir()?.join("bin");

        // Since r21 (https://github.com/android/ndk/wiki/Changelog-r21) LLVM binutils are included _for testing_;
        // Since r22 (https://github.com/android/ndk/wiki/Changelog-r22) GNU binutils are deprecated in favour of LLVM's;
        // Since r23 (https://github.com/android/ndk/wiki/Changelog-r23) GNU binutils have been removed.
        // To maintain stability with the current ndk-build crate release, prefer GNU binutils for
        // as long as it is provided by the NDK instead of trying to use llvm-* from r21 onwards.
        let gnu_bin = format!("{}-{}{}", target.ndk_triple(), name, ext);
        let gnu_path = toolchain_path.join(&gnu_bin);
        if gnu_path.exists() {
            Ok(gnu_path)
        } else {
            let llvm_bin = format!("llvm-{name}{ext}");
            let llvm_path = toolchain_path.join(&llvm_bin);
            if llvm_path.exists() {
                Ok(llvm_path)
            } else {
                Err(NdkError::ToolchainBinaryNotFound {
                    toolchain_path,
                    gnu_bin,
                    llvm_bin,
                })
            }
        }
    }

    pub fn prebuilt_dir(&self) -> Result<PathBuf, NdkError> {
        let arch = Self::host_arch()?;
        let prebuilt_dir = self
            .ndk_path
            .join("prebuilt")
            .join(format!("{arch}-x86_64"));
        if !prebuilt_dir.exists() {
            Err(NdkError::PathNotFound(prebuilt_dir))
        } else {
            Ok(prebuilt_dir)
        }
    }

    pub fn ndk_gdb(
        &self,
        launch_dir: impl AsRef<Path>,
        launch_activity: &str,
        device_serial: Option<&str>,
    ) -> Result<(), NdkError> {
        let abi = self.detect_abi(device_serial)?;
        let jni_dir = launch_dir.as_ref().join("jni");
        std::fs::create_dir_all(&jni_dir)?;
        std::fs::write(
            jni_dir.join("Android.mk"),
            format!("APP_ABI={}\nTARGET_OUT=\n", abi.android_abi()),
        )?;
        let mut ndk_gdb = Command::new(self.prebuilt_dir()?.join("bin").join(cmd!("ndk-gdb")));

        if let Some(device_serial) = &device_serial {
            ndk_gdb.arg("-s").arg(device_serial);
        }

        ndk_gdb
            .arg("--adb")
            .arg(self.adb_path()?)
            .arg("--launch")
            .arg(launch_activity)
            .current_dir(launch_dir)
            .status()?;
        Ok(())
    }

    pub fn android_user_home(&self) -> Result<PathBuf, NdkError> {
        let android_user_home = self.user_home.clone();
        std::fs::create_dir_all(&android_user_home)?;
        Ok(android_user_home)
    }

    pub fn keytool(&self) -> Result<Command, NdkError> {
        if let Ok(keytool) = which::which(bin!("keytool")) {
            return Ok(Command::new(keytool));
        }
        if let Ok(java) = std::env::var("JAVA_HOME") {
            let keytool = PathBuf::from(java).join("bin").join(bin!("keytool"));
            if keytool.exists() {
                return Ok(Command::new(keytool));
            }
        }
        Err(NdkError::CmdNotFound("keytool".to_string()))
    }

    pub fn debug_key(&self) -> Result<Key, NdkError> {
        let path = self.android_user_home()?.join("debug.keystore");
        let password = DEFAULT_DEV_KEYSTORE_PASSWORD.to_owned();

        if !path.exists() {
            let mut keytool = self.keytool()?;
            keytool
                .arg("-genkey")
                .arg("-v")
                .arg("-keystore")
                .arg(&path)
                .arg("-storepass")
                .arg(&password)
                .arg("-alias")
                .arg("androiddebugkey")
                .arg("-keypass")
                .arg(&password)
                .arg("-dname")
                .arg("CN=Android Debug,O=Android,C=US")
                .arg("-keyalg")
                .arg("RSA")
                .arg("-keysize")
                .arg("2048")
                .arg("-validity")
                .arg("10000");
            if !keytool.status()?.success() {
                return Err(NdkError::CmdFailed(Box::new(keytool)));
            }
        }
        Ok(Key { path, password })
    }

    pub fn sysroot_lib_dir(&self, target: Target) -> Result<PathBuf, NdkError> {
        let sysroot_lib_dir = self
            .toolchain_dir()?
            .join("sysroot")
            .join("usr")
            .join("lib")
            .join(target.ndk_triple());
        if !sysroot_lib_dir.exists() {
            return Err(NdkError::PathNotFound(sysroot_lib_dir));
        }
        Ok(sysroot_lib_dir)
    }

    pub fn sysroot_platform_lib_dir(
        &self,
        target: Target,
        min_sdk_version: u32,
    ) -> Result<PathBuf, NdkError> {
        let sysroot_lib_dir = self.sysroot_lib_dir(target)?;

        // Look for a platform <= min_sdk_version
        let mut tmp_platform = min_sdk_version;
        while tmp_platform > 1 {
            let path = sysroot_lib_dir.join(tmp_platform.to_string());
            if path.exists() {
                return Ok(path);
            }
            tmp_platform -= 1;
        }

        // Look for the minimum API level supported by the NDK
        let mut tmp_platform = min_sdk_version;
        while tmp_platform < 100 {
            let path = sysroot_lib_dir.join(tmp_platform.to_string());
            if path.exists() {
                return Ok(path);
            }
            tmp_platform += 1;
        }

        Err(NdkError::PlatformNotFound(min_sdk_version))
    }

    pub fn detect_abi(&self, device_serial: Option<&str>) -> Result<Target, NdkError> {
        let mut adb = self.adb(device_serial)?;

        let stdout = adb
            .arg("shell")
            .arg("getprop")
            .arg("ro.product.cpu.abi")
            .output()?
            .stdout;
        let abi = std::str::from_utf8(&stdout).or(Err(NdkError::UnsupportedTarget))?;
        Target::from_android_abi(abi.trim())
    }

    pub fn adb(&self, device_serial: Option<&str>) -> Result<Command, NdkError> {
        let mut adb = Command::new(self.adb_path()?);

        if let Some(device_serial) = device_serial {
            adb.arg("-s").arg(device_serial);
        }

        Ok(adb)
    }
}

pub struct Key {
    pub path: PathBuf,
    pub password: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore]
    fn test_detect() {
        let ndk = Ndk::from_env().unwrap();
        assert_eq!(ndk.build_tools_version(), "29.0.2");
        assert_eq!(ndk.platforms(), &[28, 29]);
    }

    /// Fake `platforms` directory that is removed again when dropped, also when a test fails
    struct FakePlatformsDir(PathBuf);

    impl FakePlatformsDir {
        fn new(test: &str, platforms: &[&str]) -> Self {
            let root =
                std::env::temp_dir().join(format!("ndk-build-{test}-{}", std::process::id()));
            for platform in platforms {
                std::fs::create_dir_all(root.join(platform)).unwrap();
            }
            Self(root)
        }
    }

    impl Drop for FakePlatformsDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn test_platform_dir_name() {
        assert_eq!(parse_platform_dir_name("android-36"), Some((36, 0)));
        assert_eq!(parse_platform_dir_name("android-36.1"), Some((36, 1)));
        assert_eq!(parse_platform_dir_name("android-37.0"), Some((37, 0)));
        assert_eq!(parse_platform_dir_name("android-36-ext19"), None);
        assert_eq!(parse_platform_dir_name("android-37.2-beta1"), None);
        assert_eq!(parse_platform_dir_name("android-Baklava"), None);
        assert_eq!(parse_platform_dir_name("something-else"), None);
    }

    #[test]
    fn test_platform_dirs() {
        let fake = FakePlatformsDir::new(
            "platform-dirs",
            &[
                "android-35",
                "android-36",
                "android-36.1",
                "android-36-ext19",
                "android-37.0",
                "android-Baklava",
            ],
        );
        let platform_dirs = parse_platform_dirs(&fake.0).unwrap();
        assert_eq!(
            platform_dirs.into_iter().collect::<Vec<_>>(),
            [
                (35, fake.0.join("android-35")),
                (36, fake.0.join("android-36.1")),
                (37, fake.0.join("android-37.0")),
            ]
        );
    }
}
