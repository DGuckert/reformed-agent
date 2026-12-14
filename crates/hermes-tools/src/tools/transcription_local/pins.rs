//! What `reformed stt install` may download, compiled in: whisper.cpp's official CPU
//! builds of release `b5907` (whisper.cpp v1.9.6) and Whisper models at a fixed Hugging
//! Face commit. Nothing reads a pin from the network. Sizes and SHA-256 digests come from
//! the GitHub release API (`digest`), from hashing each archive's members after checking
//! that digest, and from the Hugging Face tree API (LFS `oid`), on 14 December 2026.

/// A file fetched over HTTPS and accepted only at exactly this size and digest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Download {
    /// The name it is saved under.
    pub file: &'static str,
    pub url: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

/// One file taken from a runtime archive: its path in the archive, the name it is
/// installed under (a shared library is saved under the name the loader asks for, so no
/// link is needed), and its exact size and digest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Member {
    pub path: &'static str,
    pub name: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Archive {
    Zip,
    TarGz,
}

/// An official `whisper-cli` build for one host. `members` holds the executable and
/// every library it loads; nothing else in the archive is extracted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Runtime {
    pub os: &'static str,
    pub arch: &'static str,
    pub archive: Download,
    pub kind: Archive,
    /// The installed name of `whisper-cli` among `members`.
    pub executable: &'static str,
    pub members: &'static [Member],
}

/// A Whisper model by its `stt.local.model` name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Model {
    pub name: &'static str,
    pub download: Download,
}

pub const RELEASE_TAG: &str = "b5907";
#[cfg(test)]
const RELEASE: &str = "https://github.com/ggml-org/whisper.cpp/releases/download/b5907/";
#[cfg(test)]
const MODELS: &str =
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/";

/// Hosts a download may start on or be redirected to. An entry that starts with `.`
/// admits any subdomain: Hugging Face serves model files from regional hosts under
/// `hf.co` (`us.aws.cdn.hf.co` on 14 December 2026).
pub const HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "huggingface.co",
    ".hf.co",
];

const fn member(path: &'static str, name: &'static str, size: u64, sha256: &'static str) -> Member {
    Member {
        path,
        name,
        size,
        sha256,
    }
}

const fn download(
    file: &'static str,
    url: &'static str,
    size: u64,
    sha256: &'static str,
) -> Download {
    Download {
        file,
        url,
        size,
        sha256,
    }
}

#[rustfmt::skip]
pub const RUNTIMES: &[Runtime] = &[
    Runtime {
        os: "linux",
        arch: "x86_64",
        archive: download(
            "whisper-bin-ubuntu-x64.tar.gz",
            "https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-ubuntu-x64.tar.gz",
            10_413_708,
            "a6199027fe5b4239c84171d2bca4c0ff44ec86a515494d5a39b237b212d429bd",
        ),
        kind: Archive::TarGz,
        executable: "whisper-cli",
        members: &[
            member("whisper-bin-ubuntu-x64/libggml-base.so.1.0.0", "libggml-base.so.1", 937_456, "82129799e23c20a8b7c6ae813ac548130a48e2c8841fafcf57408623ab90d8ea"),
            member("whisper-bin-ubuntu-x64/libggml-cpu-alderlake.so", "libggml-cpu-alderlake.so", 1_289_752, "6dd37efbfd9f23cb3d4ba04a6f127d16491ca59e0f69f87d6b4bcc1dfd3ff635"),
            member("whisper-bin-ubuntu-x64/libggml-cpu-cannonlake.so", "libggml-cpu-cannonlake.so", 1_367_680, "4052be28aa65ad5a4aa7fd8c52066c9a47f0e2b06a3420328db2b6bc7c33af7c"),
            member("whisper-bin-ubuntu-x64/libggml-cpu-cascadelake.so", "libggml-cpu-cascadelake.so", 1_383_768, "514b7fdecf230ac949e30a6d27fb41a40cc408689538f284aaf87a52adb4c535"),
            member("whisper-bin-ubuntu-x64/libggml-cpu-cooperlake.so", "libggml-cpu-cooperlake.so", 1_383_768, "2407a276a533845bce473979d583964b5fd50c4080a9d83e577d987880d39b00"),
            member("whisper-bin-ubuntu-x64/libggml-cpu-haswell.so", "libggml-cpu-haswell.so", 1_289_752, "dd11c26406af789121d3d5be61247d2925f2cb01bbcd3f9ef9c93bf22e4b9664"),
            member("whisper-bin-ubuntu-x64/libggml-cpu-icelake.so", "libggml-cpu-icelake.so", 1_383_768, "4bb370e92365d244d3d6ceb8be2c87f4eaf04efc3fc6028472044a7de437f6f7"),
            member("whisper-bin-ubuntu-x64/libggml-cpu-ivybridge.so", "libggml-cpu-ivybridge.so", 1_222_568, "8c6a5cd0e1ba1447ee0e695abac1ce4e693058928359f2be2293fdb4121df4f7"),
            member("whisper-bin-ubuntu-x64/libggml-cpu-piledriver.so", "libggml-cpu-piledriver.so", 1_222_568, "96c8948d0e1dca13bb405722e051ed9397dc6a237c1f548a411340cc882fe2be"),
            member("whisper-bin-ubuntu-x64/libggml-cpu-sandybridge.so", "libggml-cpu-sandybridge.so", 1_235_024, "1cf09ea7e4da6c9f9145e383ac636feacbf820556d2520fedd145c398048c0c9"),
            member("whisper-bin-ubuntu-x64/libggml-cpu-sapphirerapids.so", "libggml-cpu-sapphirerapids.so", 1_650_104, "38064a45a0187027333568b60480d8a5a1e859950ecaa0a22faf613a22e2ab30"),
            member("whisper-bin-ubuntu-x64/libggml-cpu-skylakex.so", "libggml-cpu-skylakex.so", 1_367_680, "9402bd891b83264ffdc03ea521adaf5fcd03597a423f569995a21e1eb9101d4f"),
            member("whisper-bin-ubuntu-x64/libggml-cpu-sse42.so", "libggml-cpu-sse42.so", 972_104, "2a5c2e229f277ea2e2832966ee7a509bf3bcfd0095a9a46938dc308d288c3722"),
            member("whisper-bin-ubuntu-x64/libggml-cpu-x64.so", "libggml-cpu-x64.so", 972_184, "e67fea5634b1300d56f2b5152b10ef882ee75c0f2ad66066b84462422914d7de"),
            member("whisper-bin-ubuntu-x64/libggml-cpu-zen4.so", "libggml-cpu-zen4.so", 1_383_768, "64aa60f5d321ec708fef38b8425d0727a8be48e6f97962aa1f054c6286459dfb"),
            member("whisper-bin-ubuntu-x64/libggml.so.1.0.0", "libggml.so.1", 51_040, "149bbd3ffe568ec2843be25f742ac4141c77b64cbb12d0fca7cc6ab1775313d3"),
            member("whisper-bin-ubuntu-x64/libwhisper.so.1.9.6", "libwhisper.so.1", 620_168, "ce06f4d79c391f8128f8a51c885295db88be1ddba5be3efa6d4357d3265f2f1e"),
            member("whisper-bin-ubuntu-x64/whisper-cli", "whisper-cli", 976_112, "83dc7b79be42a240583f83ee7f8ebfe7b5e06b527a8f217c18a1d4101d215dff"),
        ],
    },
    Runtime {
        os: "linux",
        arch: "aarch64",
        archive: download(
            "whisper-bin-ubuntu-arm64.tar.gz",
            "https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-ubuntu-arm64.tar.gz",
            4_623_550,
            "da2e86ac058e1db0281167355428665b82c0d92e4506d186a3894bec55ceefef",
        ),
        kind: Archive::TarGz,
        executable: "whisper-cli",
        members: &[
            member("whisper-bin-ubuntu-arm64/libggml-base.so.1.0.0", "libggml-base.so.1", 838_448, "074601a8fceafd389178321d37f5e2256a63b296022e6d4ec3f50f46feb60e62"),
            member("whisper-bin-ubuntu-arm64/libggml-cpu.so", "libggml-cpu.so", 919_288, "a8cc8f21c3119138ccb5955246adf9c9c8e6f2ab595f2acb5ce7e7da1fb8e066"),
            member("whisper-bin-ubuntu-arm64/libggml.so.1.0.0", "libggml.so.1", 44_376, "e82b4833d52cba6db4fa80290c7cc4d834ed46f8a3b6cef17e24ea8094171f11"),
            member("whisper-bin-ubuntu-arm64/libwhisper.so.1.9.6", "libwhisper.so.1", 558_320, "f753a75865da1028b4fea100abda97471db77346e117d7437af43ba46a194b16"),
            member("whisper-bin-ubuntu-arm64/whisper-cli", "whisper-cli", 943_840, "33f12cea6be50d77133f34c065c5cbf8bd85af585c037d8f03011b9f365a532c"),
        ],
    },
    Runtime {
        os: "windows",
        arch: "x86_64",
        archive: download(
            "whisper-bin-x64.zip",
            "https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-x64.zip",
            9_168_428,
            "ecca07b277d943e9b9f4712856a144b857271a6b333104e511e1988e80db582b",
        ),
        kind: Archive::Zip,
        executable: "whisper-cli.exe",
        members: &[
            member("Release/ggml-base.dll", "ggml-base.dll", 730_112, "8d39c07aa87336605b9f635a620dca54717a05ee469a0a8360a98548c13f79f0"),
            member("Release/ggml-cpu-alderlake.dll", "ggml-cpu-alderlake.dll", 1_020_928, "ad8f82b0844638d32ae3430164253c2959c6ced3df91dfe537bf4a4659a78192"),
            member("Release/ggml-cpu-cannonlake.dll", "ggml-cpu-cannonlake.dll", 1_064_448, "ee77279108cabd969f343d59e1b276cd4865e253fd9a95ff2964a3ffc8deb1e1"),
            member("Release/ggml-cpu-cascadelake.dll", "ggml-cpu-cascadelake.dll", 1_069_056, "5fc36128c3fd4bdd9695a15a6fb107f0ddae8dfdfff5ebeb2c164cb86fab6c44"),
            member("Release/ggml-cpu-haswell.dll", "ggml-cpu-haswell.dll", 1_021_952, "4f73242546d21ac9d969d7f0b65b59425b6735f200a282217e4bcdb1241b7412"),
            member("Release/ggml-cpu-icelake.dll", "ggml-cpu-icelake.dll", 1_069_056, "0c81fb0c1eb667d16704db6769746452204765948e0acccf5a4ac0c24d48de87"),
            member("Release/ggml-cpu-sandybridge.dll", "ggml-cpu-sandybridge.dll", 1_051_136, "7359322839c10611644a5f4905ae2bf94727f0d75199f7952c0156bbc07428a4"),
            member("Release/ggml-cpu-skylakex.dll", "ggml-cpu-skylakex.dll", 1_064_448, "1677c24c9dfc47e78af1a23151c39d7275198bc6195c6d3c6b303ab845527d48"),
            member("Release/ggml-cpu-sse42.dll", "ggml-cpu-sse42.dll", 854_016, "12750ca1f363f89aac65897eec07e263f529fd4935d0ee12922663c7904b95e2"),
            member("Release/ggml-cpu-x64.dll", "ggml-cpu-x64.dll", 859_136, "c693e520294a5c4c664676d32a5adbd4dd4afc737abd7f722299833d46807ad1"),
            member("Release/ggml.dll", "ggml.dll", 62_464, "854b3c776bf7b5dfe12dc64206a81fece241582d49adff87346b934e1f006361"),
            member("Release/whisper-cli.exe", "whisper-cli.exe", 500_736, "5d6dfed3346283b7deda6059540903c9fcffb438bdb9691dbbef8703215e74ab"),
            member("Release/whisper.dll", "whisper.dll", 1_315_840, "9b97c86cc0980bf630c673916b2ab7a3f8f591bc8ed59361210d21d111b61e79"),
        ],
    },
    Runtime {
        os: "windows",
        arch: "x86",
        archive: download(
            "whisper-bin-Win32.zip",
            "https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-Win32.zip",
            5_742_070,
            "6758a64559eaf8a83e74b50040a234fb9a690c6e97190c1576216c90bbd8f7ec",
        ),
        kind: Archive::Zip,
        executable: "whisper-cli.exe",
        members: &[
            member("Release/ggml-base.dll", "ggml-base.dll", 519_168, "104b558b5e18faec65fb96d7203a1de9a47104b0991497bab5973c8e68f267de"),
            member("Release/ggml-cpu.dll", "ggml-cpu.dll", 952_320, "82586cee33ee725863036ff88bc86753a7278c9d8fc3b576d0ef3f32f795ce40"),
            member("Release/ggml.dll", "ggml.dll", 52_224, "3fa14b5b30e53a0ae235b0eef1afdd82a84ba280e9fe017bc5a778453c88c9b2"),
            member("Release/whisper-cli.exe", "whisper-cli.exe", 433_664, "42170d597199a9d21b49c6b2c7e3317670a37271b4689c137d66fe992f8155bc"),
            member("Release/whisper.dll", "whisper.dll", 1_202_688, "2eab8f99bc4aca5a195100103ab41929e45c583337ca2473d59efd7fabe907d2"),
        ],
    },
    Runtime {
        os: "windows",
        arch: "aarch64",
        archive: download(
            "whisper-bin-win-cpu-arm64.zip",
            "https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-win-cpu-arm64.zip",
            4_379_517,
            "4e522946827dcbc517d3cd7ee8d6cfe760e8143076924ac8513622694aa3ccfd",
        ),
        kind: Archive::Zip,
        executable: "whisper-cli.exe",
        members: &[
            member("Release/ggml-base.dll", "ggml-base.dll", 709_632, "7f6ea05a230cbceafb0ba187e640b46a30cee6f1a3ca2423374b35a0027b6c75"),
            member("Release/ggml-cpu.dll", "ggml-cpu.dll", 778_240, "5e0b67a0583bd70c62e7a9064be69bd5fac4d7d36a4f75751e882b672f25e003"),
            member("Release/ggml.dll", "ggml.dll", 59_904, "fda56544bdd8ce935aee403510437dea4ea9e0eb1a27da4f8184afed473442eb"),
            member("Release/libomp140.aarch64.dll", "libomp140.aarch64.dll", 599_504, "d2649698fc68466ee88cf58ae3ab0fab106f29326e83aaaa5643d30651a962e3"),
            member("Release/whisper-cli.exe", "whisper-cli.exe", 708_096, "b8e5a6f508956ee37e2c1f607e2b11879ef9124850b6cf5a14a0eb6565387eb7"),
            member("Release/whisper.dll", "whisper.dll", 451_584, "b14dafffcf78e6009c2df11d493a5289b1f9aa3275fdac26e5cb6be60b8ecb88"),
        ],
    },
];

/// Hosts with no official `whisper-cli`, and why; they use `stt.local.binary`.
pub const USER_PINNED: &[(&str, &str, &str)] = &[
    (
        "macos",
        "aarch64",
        "whisper.cpp publishes no macOS whisper-cli, only an xcframework library",
    ),
    (
        "macos",
        "x86_64",
        "whisper.cpp publishes no macOS whisper-cli, only an xcframework library",
    ),
    ("linux", "arm", "whisper.cpp publishes no armv7 Linux build"),
    (
        "linux",
        "riscv64",
        "whisper.cpp publishes no riscv64 Linux build",
    ),
    (
        "linux",
        "x86",
        "whisper.cpp publishes no 32-bit x86 Linux build",
    ),
];

pub const MODEL_LIST: &[Model] = &[
    Model {
        name: "tiny",
        download: download(
            "ggml-tiny.bin",
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-tiny.bin",
            77_691_713,
            "be07e048e1e599ad46341c8d2a135645097a538221678b7acdd1b1919c6e1b21",
        ),
    },
    Model {
        name: "base",
        download: download(
            "ggml-base.bin",
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-base.bin",
            147_951_465,
            "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe",
        ),
    },
    Model {
        name: "small",
        download: download(
            "ggml-small.bin",
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-small.bin",
            487_601_967,
            "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b",
        ),
    },
    Model {
        name: "medium",
        download: download(
            "ggml-medium.bin",
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-medium.bin",
            1_533_763_059,
            "6c14d5adee5f86394037b4e4e8b59f1673b6cee10e3cf0b11bbdbee79c156208",
        ),
    },
    Model {
        name: "large-v3",
        download: download(
            "ggml-large-v3.bin",
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-large-v3.bin",
            3_095_033_483,
            "64d182b440b98d5203c4f9bd541544d84c605196c4f7b845dfa11fb23594d1e2",
        ),
    },
    Model {
        name: "turbo",
        download: download(
            "ggml-large-v3-turbo.bin",
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-large-v3-turbo.bin",
            1_624_555_275,
            "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69",
        ),
    },
];

/// Silero VAD v6.2.0 for whisper.cpp, from `ggml-org/whisper-vad` at a fixed commit.
pub const VAD: Download = download(
    "ggml-silero-v6.2.0.bin",
    "https://huggingface.co/ggml-org/whisper-vad/resolve/9ffd54a1e1ee413ddf265af9913beaf518d1639b/ggml-silero-v6.2.0.bin",
    885_098,
    "2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987",
);

/// A set of pins: the compiled-in [`Pins::OFFICIAL`], or fixtures in tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pins {
    pub runtimes: &'static [Runtime],
    pub models: &'static [Model],
    pub vad: Download,
}

impl Pins {
    pub const OFFICIAL: Pins = Pins {
        runtimes: RUNTIMES,
        models: MODEL_LIST,
        vad: VAD,
    };

    /// The official build for `os`/`arch` (`std::env::consts` names).
    pub fn runtime(&self, os: &str, arch: &str) -> Option<&'static Runtime> {
        self.runtimes
            .iter()
            .find(|rt| rt.os == os && rt.arch == arch)
    }

    /// The model `stt.local.model` names; `large-v3-turbo` is accepted for `turbo`.
    pub fn model(&self, name: &str) -> Option<&'static Model> {
        let name = if name == "large-v3-turbo" {
            "turbo"
        } else {
            name
        };
        self.models.iter().find(|m| m.name == name)
    }

    /// The model names, for messages.
    pub fn model_names(&self) -> String {
        let names: Vec<&str> = self.models.iter().map(|m| m.name).collect();
        names.join(", ")
    }
}

/// Why `os`/`arch` has no official build, when it is a known case.
pub fn user_pinned_reason(os: &str, arch: &str) -> Option<&'static str> {
    USER_PINNED
        .iter()
        .find(|(o, a, _)| *o == os && *a == arch)
        .map(|(_, _, reason)| *reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex64(text: &str) -> bool {
        text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    }

    fn host_allowed(url: &str) -> bool {
        let host = url
            .strip_prefix("https://")
            .and_then(|rest| rest.split('/').next())
            .unwrap();
        HOSTS.contains(&host)
    }

    fn every_download() -> Vec<Download> {
        let mut all: Vec<Download> = RUNTIMES.iter().map(|rt| rt.archive).collect();
        all.extend(MODEL_LIST.iter().map(|m| m.download));
        all.push(VAD);
        all
    }

    #[test]
    fn every_pin_has_a_digest_a_size_and_an_allowed_https_url() {
        for d in every_download() {
            assert!(hex64(d.sha256), "{}", d.file);
            assert!(d.size > 0, "{}", d.file);
            assert!(host_allowed(d.url), "{}", d.url);
            assert!(d.url.ends_with(&format!("/{}", d.file)), "{}", d.url);
        }
        for rt in RUNTIMES {
            assert!(rt.archive.url.starts_with(RELEASE));
            assert!(rt.members.iter().any(|m| m.name == rt.executable));
            for m in rt.members {
                assert!(hex64(m.sha256) && m.size > 0, "{}", m.path);
                // Installed names are plain file names, never paths.
                assert!(!m.name.contains(['/', '\\']) && !m.name.starts_with('.'));
            }
        }
    }

    #[test]
    fn models_come_from_a_fixed_commit_not_a_branch() {
        for m in MODEL_LIST {
            assert!(m.download.url.starts_with(MODELS), "{}", m.name);
            assert!(!m.download.url.contains("/main/"));
        }
        assert!(VAD
            .url
            .contains("/resolve/9ffd54a1e1ee413ddf265af9913beaf518d1639b/"));
    }

    #[test]
    fn every_release_target_is_pinned_or_has_a_stated_reason() {
        // The targets .github/workflows/release.yml builds, by `std::env::consts` names.
        let pins = Pins::OFFICIAL;
        for (os, arch) in [
            ("linux", "x86_64"),
            ("linux", "aarch64"),
            ("windows", "x86_64"),
            ("macos", "aarch64"),
            ("macos", "x86_64"),
        ] {
            assert!(
                pins.runtime(os, arch).is_some() != user_pinned_reason(os, arch).is_some(),
                "{os}-{arch}"
            );
        }
        assert_eq!(
            pins.runtime("linux", "x86_64").unwrap().kind,
            Archive::TarGz
        );
        assert_eq!(
            pins.runtime("windows", "aarch64").unwrap().kind,
            Archive::Zip
        );
        assert_eq!(
            pins.runtime("windows", "x86").unwrap().archive.file,
            "whisper-bin-Win32.zip"
        );
        assert!(pins.runtime("linux", "riscv64").is_none());
        assert!(user_pinned_reason("freebsd", "x86_64").is_none());
        assert!(user_pinned_reason("linux", "riscv64")
            .unwrap()
            .contains("riscv64"));
    }

    #[test]
    fn model_names_follow_upstream() {
        let pins = Pins::OFFICIAL;
        assert_eq!(
            pins.model("turbo").unwrap().download.file,
            "ggml-large-v3-turbo.bin"
        );
        assert_eq!(pins.model("large-v3-turbo").unwrap().name, "turbo");
        assert_eq!(pins.model("base").unwrap().download.file, "ggml-base.bin");
        assert!(pins.model("whisper-1").is_none());
        assert_eq!(
            pins.model_names(),
            "tiny, base, small, medium, large-v3, turbo"
        );
        assert_eq!(pins.vad, VAD);
    }
}
