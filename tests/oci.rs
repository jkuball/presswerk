use presswerk::publication::{
    ArtifactKind, ArtifactStep, AssetStep, Publisher, PublisherState, Release,
};
use presswerk::publishers::Context;
use presswerk::publishers::oci::image::{
    ALIAS, Compression, ForeignAlias, IMAGE, Image, OciImageDeclaration, OciImagePublisher,
    foreign_aliases, image_index, missing_credentials,
};
use presswerk::publishers::oci::{
    BlobData, Credentials, GZIP_LAYER_MEDIA_TYPE, INDEX_MEDIA_TYPE, RegistryClient, TAG,
    ZSTD_LAYER_MEDIA_TYPE,
};
use presswerk::publishers::shared::secrets::{Credential, Secrets};
use semver::Version;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex(&Sha256::digest(bytes)))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn tar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (name, contents) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(1);
        builder.append_data(&mut header, name, *contents).unwrap();
    }
    builder.into_inner().unwrap()
}

/// A Docker image archive like the ones `dockerTools` writes, with uncompressed layers.
fn docker_archive(architecture: &str, contents: &str) -> Vec<u8> {
    let first = tar(&[("etc/greeting", contents.as_bytes())]);
    let second = tar(&[("bin/tool", architecture.as_bytes())]);
    let config = serde_json::to_vec(&json!({
        "architecture": architecture,
        "os": "linux",
        "config": { "Cmd": ["/bin/tool"] },
        "rootfs": { "type": "layers", "diff_ids": [digest(&first), digest(&second)] },
    }))
    .unwrap();
    let config_name = format!("{}.json", &digest(&config)[7..]);
    let manifest = serde_json::to_vec(&json!([{
        "Config": config_name,
        "RepoTags": ["image:latest"],
        "Layers": ["first/layer.tar", "second/layer.tar"],
    }]))
    .unwrap();
    tar(&[
        ("manifest.json", &manifest),
        (&config_name, &config),
        ("first/layer.tar", &first),
        ("second/layer.tar", &second),
    ])
}

fn docker_archive_with_layers(architecture: &str, count: usize) -> Vec<u8> {
    let layers: Vec<_> = (0..count)
        .map(|index| {
            (
                format!("{index}/layer.tar"),
                tar(&[("payload", format!("layer {index}").as_bytes())]),
            )
        })
        .collect();
    let config = serde_json::to_vec(&json!({
        "architecture": architecture,
        "os": "linux",
        "rootfs": {
            "type": "layers",
            "diff_ids": layers.iter().map(|(_, layer)| digest(layer)).collect::<Vec<_>>(),
        },
    }))
    .unwrap();
    let config_name = format!("{}.json", &digest(&config)[7..]);
    let manifest = serde_json::to_vec(&json!([{
        "Config": config_name,
        "RepoTags": ["image:latest"],
        "Layers": layers.iter().map(|(name, _)| name).collect::<Vec<_>>(),
    }]))
    .unwrap();
    let mut archive = tar::Builder::new(Vec::new());
    for (name, bytes) in &layers {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        archive
            .append_data(&mut header, name, bytes.as_slice())
            .unwrap();
    }
    for (name, bytes) in [
        (config_name.as_str(), config.as_slice()),
        ("manifest.json", manifest.as_slice()),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        archive.append_data(&mut header, name, bytes).unwrap();
    }
    archive.into_inner().unwrap()
}

fn write(directory: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = directory.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

/// A script that streams an archive, like the output of `dockerTools.streamLayeredImage`.
fn stream_script(directory: &Path, name: &str, archive: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let path = write(
        directory,
        name,
        format!("#!/bin/sh\nexec cat '{}'\n", archive.display()).as_bytes(),
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// An image and every blob it handed on, by digest.
struct Converted {
    image: Image,
    blobs: HashMap<String, Vec<u8>>,
}

impl Converted {
    /// The pushed bytes of the image's layer at `index`.
    fn layer(&self, index: usize) -> &[u8] {
        let manifest: Value = serde_json::from_slice(&self.image.manifest).unwrap();
        &self.blobs[manifest["layers"][index]["digest"].as_str().unwrap()]
    }

    fn config(&self) -> Value {
        let manifest: Value = serde_json::from_slice(&self.image.manifest).unwrap();
        serde_json::from_slice(&self.blobs[manifest["config"]["digest"].as_str().unwrap()]).unwrap()
    }
}

fn convert(platform: &str, path: &Path, compression: Compression) -> Result<Converted, String> {
    let mut blobs = HashMap::new();
    let image = Image::convert(platform, path, compression, &mut |blob| {
        let bytes = match blob.data {
            BlobData::File(file) => {
                let mut file = file;
                let mut bytes = Vec::new();
                file.rewind().unwrap();
                file.read_to_end(&mut bytes).unwrap();
                bytes
            }
            BlobData::Bytes(bytes) => bytes.to_vec(),
        };
        assert_eq!(digest(&bytes), blob.digest);
        assert_eq!(bytes.len() as u64, blob.size);
        blobs.insert(blob.digest.clone(), bytes);
        Ok(())
    })?;
    Ok(Converted { image, blobs })
}

fn gunzip(bytes: &[u8]) -> Vec<u8> {
    let mut unpacked = Vec::new();
    flate2::read::GzDecoder::new(bytes)
        .read_to_end(&mut unpacked)
        .unwrap();
    unpacked
}

#[test]
fn every_dockertools_format_converts_to_the_same_oci_image_manifest_with_gzipped_layers() {
    let directory = tempfile::tempdir().unwrap();
    let archive = docker_archive("amd64", "hello");
    let plain = write(directory.path(), "image.tar", &archive);
    let gzipped = write(directory.path(), "image.tar.gz", &gzip(&archive));
    let streamed = stream_script(directory.path(), "stream-image", &plain);

    let images: Vec<_> = [&plain, &gzipped, &streamed]
        .into_iter()
        .map(|path| convert("linux/amd64", path, Compression::default()).unwrap())
        .collect();
    assert!(
        images
            .iter()
            .all(|converted| converted.image.manifest_digest == images[0].image.manifest_digest)
    );
    let image = &images[0];
    assert_eq!(image.image.manifest_digest, digest(&image.image.manifest));

    let manifest: Value = serde_json::from_slice(&image.image.manifest).unwrap();
    assert_eq!(
        manifest["mediaType"],
        "application/vnd.oci.image.manifest.v1+json"
    );
    assert_eq!(
        manifest["config"]["mediaType"],
        "application/vnd.oci.image.config.v1+json"
    );
    let layers = manifest["layers"].as_array().unwrap();
    assert_eq!(layers.len(), 2);
    assert!(
        layers
            .iter()
            .all(|layer| layer["mediaType"] == GZIP_LAYER_MEDIA_TYPE)
    );
    // The pushed layer is the gzipped archive layer, so it decompresses to the config's diff_id.
    assert_eq!(
        json!(digest(&gunzip(image.layer(0)))),
        image.config()["rootfs"]["diff_ids"][0]
    );
}

#[test]
fn zstd_layers_decompress_to_the_configs_diff_ids() {
    let directory = tempfile::tempdir().unwrap();
    let path = write(
        directory.path(),
        "image.tar",
        &docker_archive("amd64", "hello"),
    );
    let image = convert("linux/amd64", &path, Compression::Zstd { level: 19 }).unwrap();
    let manifest: Value = serde_json::from_slice(&image.image.manifest).unwrap();
    assert_eq!(manifest["layers"][0]["mediaType"], ZSTD_LAYER_MEDIA_TYPE);
    let unpacked = zstd::decode_all(image.layer(0)).unwrap();
    assert_eq!(
        json!(digest(&unpacked)),
        image.config()["rootfs"]["diff_ids"][0]
    );
}

#[test]
fn an_image_must_match_its_declared_platform() {
    let directory = tempfile::tempdir().unwrap();
    let path = write(
        directory.path(),
        "image.tar",
        &docker_archive("arm64", "hello"),
    );
    let error = convert("linux/amd64", &path, Compression::default())
        .err()
        .unwrap();
    assert!(error.contains("built for linux/arm64"), "{error}");

    let directory_image = convert("linux/amd64", directory.path(), Compression::default())
        .err()
        .unwrap();
    assert!(directory_image.contains("not a file"), "{directory_image}");

    let failing = write(directory.path(), "failing", b"#!/bin/sh\nexit 3\n");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&failing, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert!(convert("linux/amd64", &failing, Compression::default()).is_err());
}

#[test]
fn a_noisy_image_executable_streams_its_image() {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = tempfile::tempdir().unwrap();
    let archive = write(
        directory.path(),
        "image.tar",
        &docker_archive("amd64", "hello"),
    );
    // More diagnostics than a pipe buffer holds, before and after the archive: stderr must be
    // drained while stdout is read.
    let script = format!(
        "#!/bin/sh\nhead -c 131072 /dev/zero | tr '\\0' 'x' >&2\ncat '{}'\necho done >&2\n",
        archive.display()
    );
    let path = write(directory.path(), "noisy", script.as_bytes());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();

    convert("linux/amd64", &path, Compression::default()).unwrap();
}

fn executable(directory: &Path, name: &str, script: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let path = write(directory, name, script.as_bytes());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn a_failing_image_executable_shows_its_redacted_stderr_below_the_error() {
    // Resolving a secret is what makes its value one that output never shows.
    let _secrets = Secrets::resolve_with(
        vec![(
            "oci-image.default.password".into(),
            presswerk::publishers::shared::secrets::SecretSource::Env(
                "PRESSWERK_TEST_FAILING_IMAGE_EXECUTABLE".into(),
            ),
        )],
        |_| Some("presswerk-failing-executable-sentinel".into()),
    );
    let directory = tempfile::tempdir().unwrap();
    let failing = executable(
        directory.path(),
        "failing",
        "#!/bin/sh\necho 'Creating layer 1' >&2\necho 'no presswerk-failing-executable-sentinel' >&2\nexit 3\n",
    );
    let error = convert("linux/amd64", &failing, Compression::default())
        .err()
        .unwrap();
    assert!(
        error.ends_with(
            "the image executable exited with exit status: 3:\nCreating layer 1\nno [redacted]"
        ),
        "{error}"
    );

    // The executable exits successfully, but streams no archive.
    let unreadable = executable(
        directory.path(),
        "unreadable",
        "#!/bin/sh\necho 'Creating layer 1' >&2\nhead -c 1024 /dev/zero | tr '\\0' 'x'\n",
    );
    let error = convert("linux/amd64", &unreadable, Compression::default())
        .err()
        .unwrap();
    assert!(
        error.starts_with("could not read image linux/amd64"),
        "{error}"
    );
    assert!(error.ends_with(":\nCreating layer 1"), "{error}");
}

#[test]
fn an_invalid_image_from_an_executable_shows_its_stderr() {
    let directory = tempfile::tempdir().unwrap();
    let archive = write(
        directory.path(),
        "image.tar",
        &docker_archive("arm64", "hello"),
    );
    let image = executable(
        directory.path(),
        "stream",
        &format!(
            "#!/bin/sh\necho 'Adding manifests...' >&2\ncat '{}'\n",
            archive.display()
        ),
    );
    let error = convert("linux/amd64", &image, Compression::default())
        .err()
        .unwrap();
    assert!(
        error.ends_with("the image is built for linux/arm64, but is declared as linux/amd64:\nAdding manifests..."),
        "{error}"
    );
}

#[test]
fn a_failing_image_executable_without_stderr_keeps_its_error() {
    let directory = tempfile::tempdir().unwrap();
    let failing = executable(directory.path(), "failing", "#!/bin/sh\nexit 3\n");
    let error = convert("linux/amd64", &failing, Compression::default())
        .err()
        .unwrap();
    assert_eq!(
        error,
        format!(
            "could not read image linux/amd64 ({}): the image executable exited with exit status: 3",
            failing.display()
        )
    );
}

#[test]
fn only_executables_are_run_whatever_the_file_starts_with() {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("ran");
    let script = format!("#!/bin/sh\ntouch '{}'\n", marker.display());

    let readable = write(directory.path(), "readable", script.as_bytes());
    std::fs::set_permissions(&readable, std::fs::Permissions::from_mode(0o444)).unwrap();
    assert!(convert("linux/amd64", &readable, Compression::default()).is_err());
    assert!(
        !marker.exists(),
        "a file without the executable bit was run"
    );

    let executable = write(directory.path(), "executable", script.as_bytes());
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o555)).unwrap();
    assert!(convert("linux/amd64", &executable, Compression::default()).is_err());
    assert!(marker.exists(), "an executable was not run");
}

#[test]
fn the_image_index_is_reproducible_sorted_and_annotated_with_the_version() {
    let directory = tempfile::tempdir().unwrap();
    let load = |platform: &str, architecture: &str| {
        let path = write(
            directory.path(),
            architecture,
            &docker_archive(architecture, "hello"),
        );
        convert(platform, &path, Compression::default())
            .unwrap()
            .image
    };
    let arm = load("linux/arm64", "arm64");
    let amd = load("linux/amd64", "amd64");
    let version = Version::new(1, 2, 0);
    let images = [arm, amd];
    let (index, index_digest) = image_index(&images, &version);
    let again = image_index(&images, &version);
    assert_eq!((index.clone(), index_digest.clone()), again);
    assert_eq!(index_digest, digest(&index));

    let index: Value = serde_json::from_slice(&index).unwrap();
    assert_eq!(index["mediaType"], INDEX_MEDIA_TYPE);
    assert_eq!(
        index["annotations"]["org.opencontainers.image.version"],
        "1.2.0"
    );
    let platforms: Vec<_> = index["manifests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|manifest| manifest["platform"]["architecture"].as_str().unwrap())
        .collect();
    assert_eq!(platforms, ["amd64", "arm64"]);

    assert_ne!(
        image_index(&images, &Version::new(1, 2, 1)).1,
        index_digest,
        "each version gets its own index"
    );
}

/// What the mock registry does to the next matching request instead of answering normally.
#[derive(Clone)]
enum Fault {
    /// Store the write, then answer 500, like a response lost on the way back.
    LoseResponse(&'static str),
    /// Point the tag at another digest before answering 500, like a concurrent writer.
    HijackTag(&'static str),
    /// Answer every inspection of a manifest with this status.
    InspectStatus(u16),
    /// Answer a write of this tag with 500 without storing it.
    RejectTag(&'static str),
    /// Answer every inspection of this tag with 500.
    UnreadableTag(&'static str),
    /// Reject the PUT for this numbered blob upload without storing it.
    RejectUpload(usize),
}

#[derive(Default)]
struct RegistryState {
    blobs: HashMap<String, Vec<u8>>,
    manifests: HashMap<String, (String, Vec<u8>)>,
    tags: HashMap<String, String>,
    /// How many reads of a tag still show its previous digest, or none, after it was written.
    lags: HashMap<&'static str, usize>,
    previous: HashMap<String, Option<String>>,
    writes: Vec<String>,
    faults: Vec<Fault>,
    uploads: usize,
    /// Whether anyone may pull without credentials.
    public: bool,
    /// The query and `Authorization` header of every token request.
    token_requests: Vec<(String, Option<String>)>,
    delay_uploads: bool,
    uploads_in_flight: usize,
    max_uploads_in_flight: usize,
    upload_starts: Vec<usize>,
    upload_finishes: Vec<usize>,
}

struct MockRegistry {
    address: String,
    state: Arc<Mutex<RegistryState>>,
}

impl MockRegistry {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let state = Arc::new(Mutex::new(RegistryState::default()));
        let shared = state.clone();
        let realm = format!("http://{address}/token");
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let state = shared.clone();
                let realm = realm.clone();
                thread::spawn(move || handle(stream, &state, &realm));
            }
        });
        Self { address, state }
    }

    fn repository(&self) -> String {
        format!("{}/team/app", self.address)
    }

    fn publisher(
        &self,
        images: Vec<(String, PathBuf)>,
        tags: &[&str],
        aliases: &[&str],
    ) -> OciImagePublisher {
        self.publisher_with(images, tags, aliases, "secret-password")
    }

    fn publisher_with(
        &self,
        images: Vec<(String, PathBuf)>,
        tags: &[&str],
        aliases: &[&str],
        password: &str,
    ) -> OciImagePublisher {
        let credentials = Credentials {
            username: "user".into(),
            password: password.into(),
        };
        OciImagePublisher::new(
            RegistryClient::new(&self.repository(), Some(credentials)).unwrap(),
            &self.repository(),
            tags.iter().map(|tag| (*tag).into()).collect(),
            aliases.iter().map(|alias| (*alias).into()).collect(),
            images,
            Compression::default(),
        )
        .unwrap()
    }

    fn anonymous_client(&self) -> RegistryClient {
        RegistryClient::new(&self.repository(), None).unwrap()
    }

    fn writes(&self) -> Vec<String> {
        self.state.lock().unwrap().writes.clone()
    }

    fn tag(&self, tag: &str) -> Option<String> {
        self.state.lock().unwrap().tags.get(tag).cloned()
    }

    fn set_tag(&self, tag: &str, digest: &str) {
        self.state
            .lock()
            .unwrap()
            .tags
            .insert(tag.into(), digest.into());
    }

    fn fault(&self, fault: Fault) {
        self.state.lock().unwrap().faults.push(fault);
    }

    fn lag(&self, tag: &'static str, reads: usize) {
        self.state.lock().unwrap().lags.insert(tag, reads);
    }

    fn delay_uploads(&self) {
        self.state.lock().unwrap().delay_uploads = true;
    }
}

fn respond(stream: &mut TcpStream, status: u16, headers: &[(&str, String)], body: &[u8]) {
    let mut response = format!(
        "HTTP/1.1 {status} Mock\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        response.push_str(&format!("{name}: {value}\r\n"));
    }
    response.push_str("\r\n");
    stream.write_all(response.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
}

fn handle(mut stream: TcpStream, state: &Mutex<RegistryState>, realm: &str) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap().to_owned();
    let target = parts.next().unwrap().to_owned();
    let mut headers = HashMap::new();
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':').unwrap();
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
    let length = headers
        .get("content-length")
        .map_or(0, |length| length.parse().unwrap());
    assert!(
        !headers.contains_key("transfer-encoding"),
        "uploads must declare their length"
    );
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();

    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    if path == "/token" {
        let mut state = state.lock().unwrap();
        let authorization = headers.get("authorization").cloned();
        state
            .token_requests
            .push((query.to_owned(), authorization.clone()));
        match authorization.as_deref() {
            // "user:secret-password"
            Some("Basic dXNlcjpzZWNyZXQtcGFzc3dvcmQ=") => {
                assert!(
                    query.contains("scope=repository%3Ateam%2Fapp%3Apull%2Cpush"),
                    "{query}"
                );
                respond(&mut stream, 200, &[], br#"{"token":"test-token"}"#);
            }
            None if state.public => {
                respond(&mut stream, 200, &[], br#"{"token":"anonymous-token"}"#);
            }
            _ => respond(&mut stream, 401, &[], b"{}"),
        }
        return;
    }
    let anonymous_read = headers.get("authorization").map(String::as_str)
        == Some("Bearer anonymous-token")
        && matches!(method.as_str(), "GET" | "HEAD");
    if headers.get("authorization").map(String::as_str) != Some("Bearer test-token")
        && !anonymous_read
    {
        respond(
            &mut stream,
            401,
            &[(
                "WWW-Authenticate",
                format!(
                    r#"Bearer realm="{realm}",service="mock",scope="repository:team/app:pull""#
                ),
            )],
            b"",
        );
        return;
    }

    if method == "PUT"
        && let Some(upload) = path
            .strip_prefix("/v2/team/app/blobs/uploads/")
            .and_then(|upload| upload.parse::<usize>().ok())
    {
        let delay = {
            let mut state = state.lock().unwrap();
            state.uploads_in_flight += 1;
            state.max_uploads_in_flight = state.max_uploads_in_flight.max(state.uploads_in_flight);
            state.upload_starts.push(upload);
            state
                .delay_uploads
                .then(|| Duration::from_millis((7_usize.saturating_sub(upload.min(6)) * 40) as u64))
        };
        if let Some(delay) = delay {
            thread::sleep(delay);
        }
        let mut state = state.lock().unwrap();
        state.uploads_in_flight -= 1;
        state.upload_finishes.push(upload);
    }

    let path = path.strip_prefix("/v2/team/app/").expect("repository path");
    let mut state = state.lock().unwrap();
    let state = &mut *state;
    if !matches!(method.as_str(), "GET" | "HEAD") {
        state.writes.push(format!("{method} {path}"));
    }
    let fault = state.faults.first().cloned();
    let take_fault = |state: &mut RegistryState| {
        state.faults.remove(0);
    };

    if let Some(reference) = path.strip_prefix("manifests/") {
        match method.as_str() {
            "GET" | "HEAD" => {
                if let Some(Fault::InspectStatus(status)) = fault {
                    respond(&mut stream, status, &[], b"");
                    return;
                }
                if let Some(Fault::UnreadableTag(tag)) = fault
                    && tag == reference
                {
                    respond(&mut stream, 500, &[], b"");
                    return;
                }
                let shown = match (state.previous.get(reference), state.lags.get_mut(reference)) {
                    (Some(previous), Some(reads)) if *reads > 0 => {
                        *reads -= 1;
                        previous.as_ref()
                    }
                    _ => state.tags.get(reference),
                };
                let digest = shown.cloned().unwrap_or_else(|| reference.to_owned());
                match state.manifests.get(&digest) {
                    Some((media_type, bytes)) => {
                        let headers = [
                            ("Docker-Content-Digest", digest.clone()),
                            ("Content-Type", media_type.clone()),
                        ];
                        if method == "HEAD" {
                            let mut response = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n",
                                bytes.len()
                            );
                            for (name, value) in headers {
                                response.push_str(&format!("{name}: {value}\r\n"));
                            }
                            response.push_str("\r\n");
                            stream.write_all(response.as_bytes()).unwrap();
                        } else {
                            respond(&mut stream, 200, &headers, bytes);
                        }
                    }
                    None => respond(&mut stream, 404, &[], b""),
                }
            }
            "PUT" => {
                let digest = digest(&body);
                if let Some(Fault::RejectTag(tag)) = fault
                    && tag == reference
                {
                    take_fault(state);
                    respond(&mut stream, 500, &[], b"");
                    return;
                }
                if let Some(Fault::HijackTag(tag)) = fault
                    && tag == reference
                {
                    take_fault(state);
                    state.tags.insert(tag.into(), "sha256:hijacked".into());
                    respond(&mut stream, 500, &[], b"");
                    return;
                }
                let manifest: Value = serde_json::from_slice(&body).unwrap();
                let blobs_known = manifest["layers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .chain(
                        [&manifest["config"]]
                            .into_iter()
                            .filter(|config| !config.is_null()),
                    )
                    .all(|descriptor| {
                        state
                            .blobs
                            .contains_key(descriptor["digest"].as_str().unwrap())
                    });
                let manifests_known =
                    manifest["manifests"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .all(|descriptor| {
                            state
                                .manifests
                                .contains_key(descriptor["digest"].as_str().unwrap())
                        });
                if !blobs_known
                    || !manifests_known
                    || (reference.starts_with("sha256:") && reference != digest)
                {
                    respond(&mut stream, 400, &[], b"");
                    return;
                }
                state
                    .manifests
                    .insert(digest.clone(), (headers["content-type"].clone(), body));
                if !reference.starts_with("sha256:") {
                    let previous = state.tags.insert(reference.into(), digest.clone());
                    state.previous.insert(reference.into(), previous);
                }
                if let Some(Fault::LoseResponse(target)) = fault
                    && target == reference
                {
                    take_fault(state);
                    respond(&mut stream, 500, &[], b"");
                    return;
                }
                respond(&mut stream, 201, &[("Docker-Content-Digest", digest)], b"");
            }
            _ => respond(&mut stream, 405, &[], b""),
        }
    } else if let Some(blob) = path.strip_prefix("blobs/uploads/") {
        match method.as_str() {
            "POST" => {
                state.uploads += 1;
                let location = format!("/v2/team/app/blobs/uploads/{}?state=opaque", state.uploads);
                respond(&mut stream, 202, &[("Location", location)], b"");
            }
            "PUT" => {
                assert!(!blob.is_empty());
                assert!(query.starts_with("state=opaque&digest="), "{query}");
                let expected = query.split("digest=").nth(1).unwrap().replace("%3A", ":");
                if let Some(Fault::RejectUpload(upload)) = fault
                    && blob.parse::<usize>() == Ok(upload)
                {
                    take_fault(state);
                    respond(&mut stream, 500, &[], b"");
                    return;
                }
                if digest(&body) != expected {
                    respond(&mut stream, 400, &[], b"");
                    return;
                }
                state.blobs.insert(expected.clone(), body);
                if let Some(Fault::LoseResponse(target)) = fault
                    && target == expected
                {
                    take_fault(state);
                    respond(&mut stream, 500, &[], b"");
                    return;
                }
                respond(&mut stream, 201, &[], b"");
            }
            _ => respond(&mut stream, 405, &[], b""),
        }
    } else if let Some(digest) = path.strip_prefix("blobs/") {
        let status = if state.blobs.contains_key(digest) {
            200
        } else {
            404
        };
        respond(&mut stream, status, &[], b"");
    } else {
        respond(&mut stream, 404, &[], b"");
    }
}

fn release(version: &str) -> Release {
    let version = Version::parse(version).unwrap();
    Release {
        commit: "0123456789012345678901234567890123456789".into(),
        tag: format!("v{version}"),
        version,
        notes: String::new(),
    }
}

struct Images {
    _directory: tempfile::TempDir,
    paths: Vec<(String, PathBuf)>,
}

impl Images {
    fn new(contents: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let amd = write(
            directory.path(),
            "amd64.tar.gz",
            &gzip(&docker_archive("amd64", contents)),
        );
        let arm_archive = write(
            directory.path(),
            "arm64.tar",
            &docker_archive("arm64", contents),
        );
        let arm = stream_script(directory.path(), "arm64-stream", &arm_archive);
        Self {
            _directory: directory,
            paths: vec![("linux/amd64".into(), amd), ("linux/arm64".into(), arm)],
        }
    }

    fn platforms(&self) -> Vec<(String, PathBuf)> {
        self.paths.clone()
    }

    fn load(&self) -> Vec<Converted> {
        self.paths
            .iter()
            .map(|(platform, path)| convert(platform, path, Compression::default()).unwrap())
            .collect()
    }

    fn images(&self) -> Vec<Image> {
        self.load()
            .into_iter()
            .map(|converted| converted.image)
            .collect()
    }
}

fn step(kind: ArtifactKind, name: &str, step: AssetStep) -> ArtifactStep {
    ArtifactStep {
        kind,
        name: name.into(),
        step,
    }
}

#[test]
fn pushes_a_new_release_and_a_rerun_writes_nothing() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let repository = registry.repository();
    let publisher = registry.publisher(images.platforms(), &["{version}"], &["latest"]);
    let release = release("1.0.0");

    assert_eq!(
        publisher.state(&release, &Context::detached()).unwrap(),
        PublisherState::Missing
    );
    // Each step is reported as soon as it is complete, after its writes and before the next one's.
    let streamed = Mutex::new(Vec::new());
    let record = |step: &ArtifactStep| {
        streamed
            .lock()
            .unwrap()
            .push((step.clone(), registry.writes().len()));
    };
    let steps = publisher
        .publish(&release, &Context::detached().with_progress(&record))
        .unwrap();
    let streamed = streamed.into_inner().unwrap();
    assert_eq!(
        streamed.iter().map(|(step, _)| step).collect::<Vec<_>>(),
        steps.iter().collect::<Vec<_>>()
    );
    assert!(
        streamed.windows(2).all(|pair| pair[0].1 < pair[1].1),
        "{streamed:?}"
    );
    assert_eq!(
        steps,
        [
            step(IMAGE, "linux/amd64", AssetStep::Uploaded),
            step(IMAGE, "linux/arm64", AssetStep::Uploaded),
            step(TAG, &format!("{repository}:1.0.0"), AssetStep::Uploaded),
            step(ALIAS, &format!("{repository}:latest"), AssetStep::Uploaded),
        ]
    );
    let (_, index_digest) = image_index(&images.images(), &release.version);
    assert_eq!(registry.tag("1.0.0"), Some(index_digest.clone()));
    assert_eq!(registry.tag("latest"), Some(index_digest));
    assert!(
        registry
            .writes()
            .iter()
            .all(|write| !write.contains("manifests/")
                || write.ends_with("1.0.0")
                || write.ends_with("latest")
                || write.contains("sha256:")),
    );

    // A retry with freshly loaded images reproduces the same digests and writes nothing.
    let writes = registry.writes().len();
    let rerun = registry.publisher(images.platforms(), &["{version}"], &["latest"]);
    assert_eq!(
        rerun.state(&release, &Context::detached()).unwrap(),
        PublisherState::Published
    );
    assert_eq!(
        rerun
            .complete_steps(&release, &Context::detached())
            .unwrap(),
        [
            step(IMAGE, "linux/amd64", AssetStep::AlreadyUploaded),
            step(IMAGE, "linux/arm64", AssetStep::AlreadyUploaded),
            step(
                TAG,
                &format!("{repository}:1.0.0"),
                AssetStep::AlreadyUploaded
            ),
            step(
                ALIAS,
                &format!("{repository}:latest"),
                AssetStep::AlreadyUploaded
            ),
        ]
    );
    rerun.publish(&release, &Context::detached()).unwrap();
    assert_eq!(registry.writes().len(), writes);
}

#[test]
fn layer_uploads_are_bounded_and_can_finish_out_of_order() {
    let registry = MockRegistry::start();
    registry.delay_uploads();
    let directory = tempfile::tempdir().unwrap();
    let image = write(
        directory.path(),
        "many-layers.tar",
        &docker_archive_with_layers("amd64", 8),
    );
    let expected: Value = serde_json::from_slice(
        &convert("linux/amd64", &image, Compression::default())
            .unwrap()
            .image
            .manifest,
    )
    .unwrap();
    let steps = registry
        .publisher(vec![("linux/amd64".into(), image)], &["{version}"], &[])
        .publish(&release("1.0.0"), &Context::detached())
        .unwrap();

    assert_eq!(steps[0].step, AssetStep::Uploaded);
    let state = registry.state.lock().unwrap();
    assert!((2..=6).contains(&state.max_uploads_in_flight));
    assert_ne!(state.upload_starts, state.upload_finishes);
    assert!(state.faults.is_empty());
    let index: Value = serde_json::from_slice(&state.manifests[&state.tags["1.0.0"]].1).unwrap();
    let manifest = index["manifests"][0]["digest"].as_str().unwrap();
    let actual: Value = serde_json::from_slice(&state.manifests[manifest].1).unwrap();
    assert_eq!(actual["layers"], expected["layers"]);
}

#[test]
fn a_failed_layer_upload_fails_the_image_without_writing_its_manifest() {
    let registry = MockRegistry::start();
    registry.fault(Fault::RejectUpload(3));
    let directory = tempfile::tempdir().unwrap();
    let image = write(
        directory.path(),
        "many-layers.tar",
        &docker_archive_with_layers("amd64", 8),
    );
    let error = registry
        .publisher(vec![("linux/amd64".into(), image)], &["{version}"], &[])
        .publish(&release("1.0.0"), &Context::detached())
        .unwrap_err()
        .to_string();

    assert!(error.contains("could not upload blob"), "{error}");
    assert!(error.contains("HTTP 500"), "{error}");
    let state = registry.state.lock().unwrap();
    assert!(state.faults.is_empty());
    assert!(state.manifests.is_empty() && state.tags.is_empty());
}

#[test]
fn a_failed_layer_upload_shows_what_the_image_executable_printed() {
    let registry = MockRegistry::start();
    registry.fault(Fault::RejectUpload(3));
    let directory = tempfile::tempdir().unwrap();
    let archive = write(
        directory.path(),
        "many-layers.tar",
        &docker_archive_with_layers("amd64", 8),
    );
    let image = executable(
        directory.path(),
        "stream",
        &format!(
            "#!/bin/sh\necho 'Creating layer 1 of the rejected image' >&2\ncat '{}'\n",
            archive.display()
        ),
    );
    let error = registry
        .publisher(vec![("linux/amd64".into(), image)], &["{version}"], &[])
        .publish(&release("1.0.0"), &Context::detached())
        .unwrap_err()
        .to_string();

    assert!(error.contains("could not upload blob"), "{error}");
    assert!(error.contains("HTTP 500"), "{error}");
    assert!(
        error.contains(":\nCreating layer 1 of the rejected image"),
        "{error}"
    );
    assert_eq!(
        error
            .matches("Creating layer 1 of the rejected image")
            .count(),
        1,
        "{error}"
    );
}

#[test]
fn a_deleted_tag_is_restored_without_uploading_blobs_again() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let release = release("1.0.0");
    registry
        .publisher(images.platforms(), &["{version}"], &[])
        .publish(&release, &Context::detached())
        .unwrap();
    let digest = registry.tag("1.0.0").unwrap();
    registry.state.lock().unwrap().tags.remove("1.0.0");
    let writes = registry.writes().len();

    let publisher = registry.publisher(images.platforms(), &["{version}"], &[]);
    assert_eq!(
        publisher.state(&release, &Context::detached()).unwrap(),
        PublisherState::Missing
    );
    let steps = publisher.publish(&release, &Context::detached()).unwrap();
    assert_eq!(steps[0].step, AssetStep::AlreadyUploaded);
    assert_eq!(steps[2].step, AssetStep::Uploaded);
    assert_eq!(registry.writes()[writes..], ["PUT manifests/1.0.0"]);
    assert_eq!(registry.tag("1.0.0"), Some(digest));
}

#[test]
fn a_tag_that_points_elsewhere_conflicts_before_anything_is_written() {
    let registry = MockRegistry::start();
    let release = release("1.0.0");
    let other = Images::new("other");
    registry
        .publisher(other.platforms(), &["{version}"], &[])
        .publish(&release, &Context::detached())
        .unwrap();
    let other_digest = registry.tag("1.0.0").unwrap();
    let writes = registry.writes().len();

    let images = Images::new("hello");
    let publisher = registry.publisher(images.platforms(), &["{version}"], &["latest"]);
    let PublisherState::Conflicting(message) =
        publisher.state(&release, &Context::detached()).unwrap()
    else {
        panic!("expected a conflict");
    };
    assert!(
        message.contains(&format!("points to {other_digest}")),
        "{message}"
    );
    let error = publisher
        .publish(&release, &Context::detached())
        .unwrap_err()
        .to_string();
    assert!(error.contains("points to"), "{error}");
    assert_eq!(registry.writes().len(), writes);
    assert_eq!(registry.tag("1.0.0"), Some(other_digest));
}

#[test]
fn an_unknown_tag_state_fails_closed() {
    let registry = MockRegistry::start();
    registry.fault(Fault::InspectStatus(500));
    let images = Images::new("hello");
    let publisher = registry.publisher(images.platforms(), &["{version}"], &[]);
    let error = publisher
        .state(&release("1.0.0"), &Context::detached())
        .unwrap_err()
        .to_string();
    assert!(error.contains("cannot tell"), "{error}");
    assert!(
        publisher
            .publish(&release("1.0.0"), &Context::detached())
            .is_err()
    );
    assert!(registry.writes().is_empty());
}

#[test]
fn a_published_release_is_recognized_by_its_store_paths_without_reading_its_images() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let release = release("1.0.0");
    registry
        .publisher(images.platforms(), &["{version}"], &["latest"])
        .publish(&release, &Context::detached())
        .unwrap();

    // The same store paths, now unreadable: a complete release needs none of them.
    for (_, path) in images.platforms() {
        std::fs::remove_file(path).unwrap();
    }
    let rerun = registry.publisher(images.platforms(), &["{version}"], &["latest"]);
    assert_eq!(
        rerun.state(&release, &Context::detached()).unwrap(),
        PublisherState::Published
    );

    // Another compressor would produce other layer and index digests; the index still counts as
    // this release's as long as it records the same store paths.
    let index_digest = registry.tag("1.0.0").unwrap();
    let recompressed = {
        let mut state = registry.state.lock().unwrap();
        let (media_type, bytes) = state.manifests[&index_digest].clone();
        let mut index: Value = serde_json::from_slice(&bytes).unwrap();
        index["manifests"][0]["digest"] = json!(format!("sha256:{}", "0".repeat(64)));
        let bytes = serde_json::to_vec(&index).unwrap();
        let digest = digest(&bytes);
        state.manifests.insert(digest.clone(), (media_type, bytes));
        digest
    };
    registry.set_tag("1.0.0", &recompressed);
    registry.set_tag("latest", &recompressed);
    assert_eq!(
        rerun.state(&release, &Context::detached()).unwrap(),
        PublisherState::Published
    );
    let steps = rerun.publish(&release, &Context::detached()).unwrap();
    assert!(
        steps
            .iter()
            .all(|step| step.step == AssetStep::AlreadyUploaded),
        "{steps:?}"
    );
    assert_eq!(registry.tag("1.0.0"), Some(recompressed));
}

#[test]
fn another_compression_on_a_rerun_is_no_conflict() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let release = release("1.0.0");
    registry
        .publisher(images.platforms(), &["{version}"], &[])
        .publish(&release, &Context::detached())
        .unwrap();
    let zstd = OciImagePublisher::new(
        RegistryClient::new(
            &registry.repository(),
            Some(Credentials {
                username: "user".into(),
                password: "secret-password".into(),
            }),
        )
        .unwrap(),
        &registry.repository(),
        vec!["{version}".into()],
        vec![],
        images.platforms(),
        Compression::Zstd { level: 3 },
    )
    .unwrap();
    assert_eq!(
        zstd.state(&release, &Context::detached()).unwrap(),
        PublisherState::Published
    );
}

#[test]
fn a_wrong_platform_is_found_while_pushing_and_writes_no_manifest_or_tag() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    // The amd64 archive declared as arm64.
    let (_, amd) = images.platforms().remove(0);
    let publisher = registry.publisher(vec![("linux/arm64".into(), amd)], &["{version}"], &[]);
    let release = release("1.0.0");
    // The preflight reads no image.
    assert_eq!(
        publisher.state(&release, &Context::detached()).unwrap(),
        PublisherState::Missing
    );
    let error = publisher
        .publish(&release, &Context::detached())
        .unwrap_err()
        .to_string();
    assert!(error.contains("declared as linux/arm64"), "{error}");
    let state = registry.state.lock().unwrap();
    assert!(state.manifests.is_empty() && state.tags.is_empty());
}

#[test]
fn small_layers_stay_in_memory_and_large_ones_go_to_an_unnamed_file() {
    let directory = tempfile::tempdir().unwrap();
    // Noise that does not compress, larger than what is kept in memory.
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let noise: Vec<u8> = (0..(65 << 20) / 8)
        .flat_map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()
        })
        .collect();
    let small = tar(&[("etc/greeting", b"hello")]);
    let large = tar(&[("noise", &noise)]);
    let config = serde_json::to_vec(&json!({ "architecture": "amd64", "os": "linux" })).unwrap();
    let manifest = serde_json::to_vec(&json!([{
        "Config": "config.json",
        "Layers": ["small/layer.tar", "large/layer.tar"],
    }]))
    .unwrap();
    let path = write(
        directory.path(),
        "image.tar",
        &tar(&[
            ("small/layer.tar", &small),
            ("large/layer.tar", &large),
            ("config.json", &config),
            ("manifest.json", &manifest),
        ]),
    );
    let mut kinds = Vec::new();
    Image::convert(
        "linux/amd64",
        &path,
        Compression::Zstd { level: 1 },
        &mut |blob| {
            kinds.push(match blob.data {
                BlobData::Bytes(_) => "memory",
                BlobData::File(file) => {
                    let mut file = file;
                    file.rewind().unwrap();
                    assert_eq!(zstd::decode_all(file).unwrap(), large);
                    "file"
                }
            });
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(kinds, ["memory", "file", "memory"]);
}

/// An archive whose second layer is a link to the first, as `docker save` writes repeated layers.
fn archive_with_linked_layer(link: tar::EntryType, target: &str) -> Vec<u8> {
    let layer = tar(&[("etc/greeting", b"hello")]);
    let config = serde_json::to_vec(&json!({
        "architecture": "amd64",
        "os": "linux",
        "rootfs": { "type": "layers", "diff_ids": [digest(&layer), digest(&layer)] },
    }))
    .unwrap();
    let manifest = serde_json::to_vec(&json!([{
        "Config": "config.json",
        "Layers": ["first/layer.tar", "./second/layer.tar"],
    }]))
    .unwrap();
    let mut builder = tar::Builder::new(Vec::new());
    for (name, contents) in [
        ("first/layer.tar", layer.as_slice()),
        ("config.json", &config),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o644);
        builder.append_data(&mut header, name, contents).unwrap();
    }
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(link);
    header.set_size(0);
    builder
        .append_link(&mut header, "second/layer.tar", target)
        .unwrap();
    let mut header = tar::Header::new_gnu();
    header.set_size(manifest.len() as u64);
    header.set_mode(0o644);
    builder
        .append_data(&mut header, "manifest.json", manifest.as_slice())
        .unwrap();
    builder.into_inner().unwrap()
}

#[test]
fn linked_layers_are_followed_and_kept_once() {
    let directory = tempfile::tempdir().unwrap();
    for (name, link, target) in [
        ("symlink.tar", tar::EntryType::Symlink, "../first/layer.tar"),
        ("hardlink.tar", tar::EntryType::Link, "first/layer.tar"),
    ] {
        let path = write(
            directory.path(),
            name,
            &archive_with_linked_layer(link, target),
        );
        let image = convert("linux/amd64", &path, Compression::default()).unwrap();
        let manifest: Value = serde_json::from_slice(&image.image.manifest).unwrap();
        assert_eq!(manifest["layers"][0], manifest["layers"][1]);
        assert_eq!(gunzip(image.layer(1)), tar(&[("etc/greeting", b"hello")]));
    }

    let path = write(
        directory.path(),
        "escaping.tar",
        &archive_with_linked_layer(tar::EntryType::Symlink, "../../outside.tar"),
    );
    let error = convert("linux/amd64", &path, Compression::default())
        .err()
        .unwrap();
    assert!(error.contains("no file"), "{error}");
}

fn append(builder: &mut tar::Builder<Vec<u8>>, name: &str, contents: &[u8]) {
    let mut header = tar::Header::new_gnu();
    header.set_size(contents.len() as u64);
    header.set_mode(0o644);
    builder.append_data(&mut header, name, contents).unwrap();
}

fn append_link(
    builder: &mut tar::Builder<Vec<u8>>,
    kind: tar::EntryType,
    name: &str,
    target: &str,
) {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(kind);
    header.set_size(0);
    builder.append_link(&mut header, name, target).unwrap();
}

#[test]
fn a_later_entry_replaces_an_earlier_one_as_tar_extraction_does() {
    let directory = tempfile::tempdir().unwrap();
    let first = tar(&[("etc/greeting", b"hello")]);
    let second = tar(&[("etc/greeting", b"bye")]);
    let config = |layer: &[u8]| {
        serde_json::to_vec(&json!({
            "architecture": "amd64",
            "os": "linux",
            "rootfs": { "type": "layers", "diff_ids": [digest(layer)] },
        }))
        .unwrap()
    };
    let manifest =
        serde_json::to_vec(&json!([{ "Config": "config.json", "Layers": ["b.tar"] }])).unwrap();

    // A hard link keeps the file its target was when the link was written.
    let mut builder = tar::Builder::new(Vec::new());
    append(&mut builder, "a.tar", &first);
    append_link(&mut builder, tar::EntryType::Link, "b.tar", "a.tar");
    append(&mut builder, "a.tar", &second);
    append(&mut builder, "config.json", &config(&first));
    append(&mut builder, "manifest.json", &manifest);
    let path = write(
        directory.path(),
        "hardlink.tar",
        &builder.into_inner().unwrap(),
    );
    let image = convert("linux/amd64", &path, Compression::default()).unwrap();
    assert_eq!(gunzip(image.layer(0)), first);

    // A hard link to a symbolic link is not followed, as it would follow later entries.
    let manifest_in_dir =
        serde_json::to_vec(&json!([{ "Config": "config.json", "Layers": ["dir/b.tar"] }])).unwrap();
    let mut builder = tar::Builder::new(Vec::new());
    append(&mut builder, "dir/x.tar", &first);
    append_link(&mut builder, tar::EntryType::Symlink, "dir/s.tar", "x.tar");
    append_link(&mut builder, tar::EntryType::Link, "dir/b.tar", "dir/s.tar");
    append(&mut builder, "dir/x.tar", &second);
    append(&mut builder, "config.json", &config(&first));
    append(&mut builder, "manifest.json", &manifest_in_dir);
    let path = write(
        directory.path(),
        "hardlinked-symlink.tar",
        &builder.into_inner().unwrap(),
    );
    let error = convert("linux/amd64", &path, Compression::default())
        .err()
        .unwrap();
    assert!(error.contains("no file"), "{error}");

    // A link that leaves the archive still replaces the file before it.
    let mut builder = tar::Builder::new(Vec::new());
    append(&mut builder, "b.tar", &first);
    append(&mut builder, "config.json", &config(&first));
    append_link(
        &mut builder,
        tar::EntryType::Symlink,
        "config.json",
        "../../outside",
    );
    append(&mut builder, "manifest.json", &manifest);
    let path = write(
        directory.path(),
        "escaping.tar",
        &builder.into_inner().unwrap(),
    );
    let error = convert("linux/amd64", &path, Compression::default())
        .err()
        .unwrap();
    assert!(error.contains("no file"), "{error}");
}

#[test]
fn a_manifest_cannot_name_files_outside_the_archive() {
    let directory = tempfile::tempdir().unwrap();
    let manifest =
        serde_json::to_vec(&json!([{ "Config": "../config.json", "Layers": [] }])).unwrap();
    let path = write(
        directory.path(),
        "image.tar",
        &tar(&[("manifest.json", &manifest)]),
    );
    let error = convert("linux/amd64", &path, Compression::default())
        .err()
        .unwrap();
    assert!(error.contains("outside itself"), "{error}");
}

#[test]
fn an_index_with_two_manifests_for_one_platform_is_not_the_release() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let release = release("1.0.0");
    let publisher = registry.publisher(images.platforms(), &["{version}"], &[]);
    publisher.publish(&release, &Context::detached()).unwrap();

    // Another linux/amd64 manifest ahead of the release's own, which a client could pick.
    let foreign = {
        let mut state = registry.state.lock().unwrap();
        let index_digest = state.tags["1.0.0"].clone();
        let mut index: Value = serde_json::from_slice(&state.manifests[&index_digest].1).unwrap();
        let mut other = index["manifests"][0].clone();
        other["digest"] = json!(format!("sha256:{}", "1".repeat(64)));
        other["annotations"]["dev.presswerk.origin"] = json!("/nix/store/other-image");
        index["manifests"].as_array_mut().unwrap().insert(0, other);
        let bytes = serde_json::to_vec(&index).unwrap();
        let digest = digest(&bytes);
        state
            .manifests
            .insert(digest.clone(), (INDEX_MEDIA_TYPE.into(), bytes));
        digest
    };
    registry.set_tag("1.0.0", &foreign);
    assert!(matches!(
        publisher.state(&release, &Context::detached()).unwrap(),
        PublisherState::Conflicting(_)
    ));
}

#[test]
fn an_index_of_other_store_paths_for_the_same_version_is_a_conflict() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let release = release("1.0.0");
    registry
        .publisher(images.platforms(), &["{version}"], &[])
        .publish(&release, &Context::detached())
        .unwrap();
    let other = Images::new("hello");
    let state = registry
        .publisher(other.platforms(), &["{version}"], &[])
        .state(&release, &Context::detached())
        .unwrap();
    assert!(
        matches!(&state, PublisherState::Conflicting(message) if message.contains("not the image index of version 1.0.0")),
        "{state:?}"
    );
}

#[test]
fn lost_responses_are_inspected_again_and_accepted_only_when_matching() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let loaded = images.load();
    let manifest: Value = serde_json::from_slice(&loaded[0].image.manifest).unwrap();
    let layer = manifest["layers"][0]["digest"].as_str().unwrap().to_owned();
    registry.fault(Fault::LoseResponse(Box::leak(layer.into_boxed_str())));
    registry.fault(Fault::LoseResponse("1.0.0"));
    registry
        .publisher(images.platforms(), &["{version}"], &[])
        .publish(&release("1.0.0"), &Context::detached())
        .unwrap();
    assert!(registry.state.lock().unwrap().faults.is_empty());
}

#[test]
fn a_tag_written_concurrently_to_another_image_is_a_conflict() {
    let registry = MockRegistry::start();
    registry.fault(Fault::HijackTag("1.0.0"));
    let images = Images::new("hello");
    let error = registry
        .publisher(images.platforms(), &["{version}"], &[])
        .publish(&release("1.0.0"), &Context::detached())
        .unwrap_err()
        .to_string();
    assert!(error.contains("could not push"), "{error}");
    assert_eq!(registry.tag("1.0.0").as_deref(), Some("sha256:hijacked"));
}

#[test]
fn major_and_minor_aliases_follow_their_own_line() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let (tags, aliases) = (["{version}"], ["latest", "{major}", "{major}.{minor}"]);
    for version in ["1.4.0", "2.0.0", "1.4.1"] {
        registry
            .publisher(images.platforms(), &tags, &aliases)
            .publish(&release(version), &Context::detached())
            .unwrap();
    }
    // The maintenance release moves the aliases of its own line, not `latest`.
    assert_eq!(registry.tag("latest"), registry.tag("2.0.0"));
    assert_eq!(registry.tag("2"), registry.tag("2.0.0"));
    assert_eq!(registry.tag("2.0"), registry.tag("2.0.0"));
    assert_eq!(registry.tag("1"), registry.tag("1.4.1"));
    assert_eq!(registry.tag("1.4"), registry.tag("1.4.1"));
}

#[test]
fn aliases_move_only_to_a_higher_final_version() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let repository = registry.repository();
    let (tags, aliases) = (["{version}"], ["latest"]);
    let alias = |steps: Vec<ArtifactStep>| steps.last().unwrap().step.clone();

    registry
        .publisher(images.platforms(), &tags, &aliases)
        .publish(&release("1.1.0"), &Context::detached())
        .unwrap();
    let latest = registry.tag("latest").unwrap();

    // An older maintenance release leaves `latest` alone.
    let older = registry.publisher(images.platforms(), &tags, &aliases);
    let steps = older
        .publish(&release("1.0.1"), &Context::detached())
        .unwrap();
    assert_eq!(alias(steps), AssetStep::Kept("1.1.0 is higher".into()));
    assert_eq!(registry.tag("latest"), Some(latest.clone()));
    assert_eq!(
        older
            .state(&release("1.0.1"), &Context::detached())
            .unwrap(),
        PublisherState::Published
    );

    // A pre-release never moves it.
    let steps = registry
        .publisher(images.platforms(), &tags, &aliases)
        .publish(&release("1.2.0-rc.1"), &Context::detached())
        .unwrap();
    assert_eq!(alias(steps), AssetStep::Kept("pre-release".into()));
    assert_eq!(registry.tag("latest"), Some(latest.clone()));

    // A higher final release moves it.
    let newer = registry.publisher(images.platforms(), &tags, &aliases);
    assert_eq!(
        newer
            .state(&release("1.2.0"), &Context::detached())
            .unwrap(),
        PublisherState::Missing
    );
    let steps = newer
        .publish(&release("1.2.0"), &Context::detached())
        .unwrap();
    assert_eq!(
        steps.last().unwrap(),
        &step(ALIAS, &format!("{repository}:latest"), AssetStep::Uploaded)
    );
    assert_eq!(registry.tag("latest"), registry.tag("1.2.0"));

    // An alias pushed by something else, without a version annotation, is not taken over.
    registry.set_tag("stable", &latest);
    {
        let mut state = registry.state.lock().unwrap();
        let foreign = br#"{"schemaVersion":2,"mediaType":"application/vnd.oci.image.index.v1+json","manifests":[]}"#.to_vec();
        let digest = digest(&foreign);
        state
            .manifests
            .insert(digest.clone(), (INDEX_MEDIA_TYPE.into(), foreign));
        state.tags.insert("stable".into(), digest);
    }
    let steps = registry
        .publisher(images.platforms(), &["{version}"], &["stable"])
        .publish(&release("1.3.0"), &Context::detached())
        .unwrap();
    let AssetStep::Kept(reason) = alias(steps) else {
        panic!("expected the foreign alias to be kept");
    };
    assert!(reason.contains("without a version annotation"), "{reason}");
}

#[test]
fn an_impure_pre_release_moves_its_aliases_forward_only() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let repository = registry.repository();
    let impure = |aliases: &[&str]| {
        registry
            .publisher(images.platforms(), &["{version}"], aliases)
            .with_impure(true)
    };
    let alias = |steps: Vec<ArtifactStep>| steps.last().unwrap().step.clone();

    let newer = release("1.3.0-pr123.1795962700.gbbb");
    impure(&["pr123"])
        .publish(&newer, &Context::detached())
        .unwrap();
    assert_eq!(
        registry.tag("pr123"),
        registry.tag("1.3.0-pr123.1795962700.gbbb")
    );

    // An older build that finishes later leaves the alias at the newer one.
    let older = release("1.3.0-pr123.1795962600.gaaa");
    let steps = impure(&["pr123"])
        .publish(&older, &Context::detached())
        .unwrap();
    assert_eq!(
        alias(steps),
        AssetStep::Kept("1.3.0-pr123.1795962700.gbbb is higher".into())
    );
    assert_eq!(
        registry.tag("pr123"),
        registry.tag("1.3.0-pr123.1795962700.gbbb")
    );

    // Without --impure, the same pre-release moves nothing.
    let steps = registry
        .publisher(images.platforms(), &["{version}"], &["pr124"])
        .publish(
            &release("1.3.0-pr124.1795962800.gccc"),
            &Context::detached(),
        )
        .unwrap();
    assert_eq!(alias(steps), AssetStep::Kept("pre-release".into()));
    assert_eq!(registry.tag("pr124"), None);

    // A publisher without tags moves nothing but its aliases, and a rerun writes nothing.
    let only_aliases = registry
        .publisher(images.platforms(), &[], &["latest"])
        .with_impure(true);
    let build = release("0.0.1-main.1795962900.gddd");
    assert_eq!(
        only_aliases.state(&build, &Context::detached()).unwrap(),
        PublisherState::Missing
    );
    let steps = only_aliases.publish(&build, &Context::detached()).unwrap();
    assert_eq!(
        steps.last().unwrap(),
        &step(ALIAS, &format!("{repository}:latest"), AssetStep::Uploaded)
    );
    assert!(registry.tag("0.0.1-main.1795962900.gddd").is_none());
    assert_eq!(
        only_aliases.state(&build, &Context::detached()).unwrap(),
        PublisherState::Published
    );
    let writes = registry.writes().len();
    only_aliases.publish(&build, &Context::detached()).unwrap();
    assert_eq!(registry.writes().len(), writes);
    // Different images under the same version fail before anything is written.
    let other = Images::new("other");
    let conflicting = registry
        .publisher(other.platforms(), &[], &["latest"])
        .with_impure(true);
    assert!(matches!(
        conflicting.state(&build, &Context::detached()).unwrap(),
        PublisherState::Conflicting(_)
    ));
}

#[test]
fn a_public_repository_is_read_anonymously_with_pull_access_only() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    registry
        .publisher(images.platforms(), &["{version}"], &[])
        .publish(&release("1.0.0"), &Context::detached())
        .unwrap();
    let pushed = registry.tag("1.0.0").unwrap();
    let mut state = registry.state.lock().unwrap();
    state.public = true;
    state.token_requests.clear();
    drop(state);

    let client = registry.anonymous_client();
    let (digest, _) = client.manifest("1.0.0").unwrap().unwrap();
    assert_eq!(digest, pushed);
    assert_eq!(client.manifest("2.0.0").unwrap(), None);

    let requests = registry.state.lock().unwrap().token_requests.clone();
    assert_eq!(
        requests,
        [(
            "service=mock&scope=repository%3Ateam%2Fapp%3Apull".to_owned(),
            None
        )]
    );
}

#[test]
fn a_private_repository_rejects_an_anonymous_read() {
    let registry = MockRegistry::start();
    let error = registry
        .anonymous_client()
        .manifest("1.0.0")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("does not seem to be publicly readable"),
        "{error}"
    );
    assert!(error.contains("public = true"), "{error}");
}

#[test]
fn credentials_are_checked_and_never_printed() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let publisher =
        registry.publisher_with(images.platforms(), &["{version}"], &[], "wrong-password");
    let error = publisher
        .state(&release("1.0.0"), &Context::detached())
        .unwrap_err()
        .to_string();
    assert!(error.contains("rejected the credentials"), "{error}");
    assert!(!error.contains("wrong-password"));
    assert!(!format!("{publisher:?}").contains("wrong-password"));

    let unset = Secrets::default();
    let missing = Credentials::resolve(
        &Credential::env("PRESSWERK_TEST_UNSET_USERNAME"),
        &Credential::env("PRESSWERK_TEST_UNSET_PASSWORD"),
        &unset,
    )
    .unwrap_err()
    .to_string();
    assert!(
        missing.contains("PRESSWERK_TEST_UNSET_USERNAME"),
        "{missing}"
    );

    // A literal username needs no variable; only the password is read.
    let missing = Credentials::resolve(
        &Credential::Value("oauth2accesstoken".into()),
        &Credential::env("PRESSWERK_TEST_UNSET_PASSWORD"),
        &unset,
    )
    .unwrap_err()
    .to_string();
    assert!(
        missing.contains("PRESSWERK_TEST_UNSET_PASSWORD"),
        "{missing}"
    );
}

#[test]
fn a_failed_alias_is_a_warning_that_a_rerun_repairs() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let repository = registry.repository();
    let (tags, aliases) = (["{version}"], ["latest"]);
    let release = release("1.0.0");
    registry.fault(Fault::RejectTag("latest"));

    let publisher = registry.publisher(images.platforms(), &tags, &aliases);
    let steps = publisher.publish(&release, &Context::detached()).unwrap();
    let alias = steps.last().unwrap();
    assert_eq!(alias.name, format!("{repository}:latest"));
    let AssetStep::Warning(reason) = &alias.step else {
        panic!("expected a warning, got {alias:?}");
    };
    assert!(reason.contains("HTTP 500"), "{reason}");
    assert_eq!(
        steps[2].step,
        AssetStep::Uploaded,
        "the version tag is pushed"
    );
    assert!(registry.tag("latest").is_none());
    assert_eq!(
        publisher.state(&release, &Context::detached()).unwrap(),
        PublisherState::AliasesPending
    );

    let rerun = registry.publisher(images.platforms(), &tags, &aliases);
    let steps = rerun.publish(&release, &Context::detached()).unwrap();
    assert_eq!(steps[2].step, AssetStep::AlreadyUploaded);
    assert_eq!(steps.last().unwrap().step, AssetStep::Uploaded);
    assert_eq!(registry.tag("latest"), registry.tag("1.0.0"));
    assert_eq!(
        rerun.state(&release, &Context::detached()).unwrap(),
        PublisherState::Published
    );
}

#[test]
fn tags_and_aliases_the_registry_shows_late_are_published() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let publisher = || {
        registry
            .publisher(
                images.platforms(),
                &["{version}", "v{version}"],
                &["latest"],
            )
            .with_verify_delays(vec![Duration::ZERO; 2])
    };
    // At first nothing is under `latest`, then the release before.
    for (version, tag) in [("1.0.0", "v1.0.0"), ("1.1.0", "v1.1.0")] {
        registry.lag(tag, 2);
        registry.lag("latest", 2);
        let steps = publisher()
            .publish(&release(version), &Context::detached())
            .unwrap();
        let steps: Vec<_> = steps.into_iter().skip(2).map(|step| step.step).collect();
        assert_eq!(steps, vec![AssetStep::Uploaded; 3], "{version}");
        assert_eq!(registry.tag("latest"), registry.tag(version));
    }
}

#[test]
fn a_tag_the_registry_never_shows_fails_and_an_alias_is_a_warning() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let publish = |version| {
        registry
            .publisher(images.platforms(), &["{version}"], &["latest"])
            .with_verify_delays(vec![Duration::ZERO; 2])
            .publish(&release(version), &Context::detached())
    };

    registry.lag("latest", usize::MAX);
    let steps = publish("1.0.0").unwrap();
    assert_eq!(steps[2].step, AssetStep::Uploaded);
    assert_eq!(
        steps.last().unwrap().step,
        AssetStep::Warning("the registry did not keep the alias".into())
    );

    registry.lag("1.1.0", usize::MAX);
    assert_eq!(
        publish("1.1.0").unwrap_err().to_string(),
        format!("{} was not published: Missing", registry.repository())
    );
}

#[test]
fn an_unreadable_alias_is_a_warning_while_the_release_completes() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let release = release("1.0.0");
    registry.fault(Fault::UnreadableTag("latest"));

    let publisher = registry.publisher(images.platforms(), &["{version}"], &["latest"]);
    assert_eq!(
        publisher.state(&release, &Context::detached()).unwrap(),
        PublisherState::Missing
    );
    let steps = publisher.publish(&release, &Context::detached()).unwrap();
    assert_eq!(steps[2].step, AssetStep::Uploaded);
    let AssetStep::Warning(reason) = &steps.last().unwrap().step else {
        panic!("expected a warning");
    };
    assert!(reason.contains("cannot tell"), "{reason}");
    assert!(
        registry.tag("latest").is_none(),
        "an unreadable alias is not overwritten"
    );
    assert_eq!(
        publisher.state(&release, &Context::detached()).unwrap(),
        PublisherState::AliasesPending
    );
}

impl MockRegistry {
    /// Push an index without a version annotation, as a tool before Presswerk did, under `tags`.
    fn push_foreign(&self, contents: &str, tags: &[&str]) -> String {
        let foreign = json!({
            "schemaVersion": 2,
            "mediaType": INDEX_MEDIA_TYPE,
            "manifests": [],
            "annotations": { "org.opencontainers.image.description": contents },
        })
        .to_string()
        .into_bytes();
        let digest = digest(&foreign);
        let mut state = self.state.lock().unwrap();
        state
            .manifests
            .insert(digest.clone(), (INDEX_MEDIA_TYPE.into(), foreign));
        for tag in tags {
            state.tags.insert((*tag).into(), digest.clone());
        }
        digest
    }
}

/// Publish `1.0.1` after a trusted predecessor `1.0.0` that another tool released.
fn publish_after_foreign_predecessor(
    registry: &MockRegistry,
    images: &Images,
    predecessor: Option<&str>,
) -> AssetStep {
    let publisher = registry
        .publisher(images.platforms(), &["{version}"], &["latest"])
        .with_trusted_predecessor(predecessor.map(|version| Version::parse(version).unwrap()));
    let steps = publisher
        .publish(&release("1.0.1"), &Context::detached())
        .unwrap();
    steps.last().unwrap().step.clone()
}

#[test]
fn an_alias_of_the_trusted_predecessor_is_taken_over() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let foreign = registry.push_foreign("old tool", &["1.0.0", "latest"]);

    let step = publish_after_foreign_predecessor(&registry, &images, Some("1.0.0"));
    assert_eq!(step, AssetStep::TakenOver);
    assert_eq!(registry.tag("latest"), registry.tag("1.0.1"));
    assert_eq!(registry.tag("1.0.0"), Some(foreign));

    // From then on, the alias is Presswerk's own.
    let rerun = registry
        .publisher(images.platforms(), &["{version}"], &["latest"])
        .with_trusted_predecessor(Some(Version::new(1, 0, 0)));
    assert_eq!(
        rerun
            .state(&release("1.0.1"), &Context::detached())
            .unwrap(),
        PublisherState::Published
    );
    let steps = rerun
        .publish(&release("1.0.1"), &Context::detached())
        .unwrap();
    assert_eq!(steps.last().unwrap().step, AssetStep::AlreadyUploaded);
}

#[test]
fn an_alias_of_another_image_than_the_trusted_predecessor_is_kept() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    registry.push_foreign("old release", &["1.0.0"]);
    let foreign = registry.push_foreign("hand-pushed", &["latest"]);

    let step = publish_after_foreign_predecessor(&registry, &images, Some("1.0.0"));
    assert_eq!(
        step,
        AssetStep::Kept(format!("points to {foreign} without a version annotation"))
    );
    assert_eq!(registry.tag("latest"), Some(foreign));
}

#[test]
fn an_alias_is_kept_when_the_trusted_predecessor_has_no_tag() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let foreign = registry.push_foreign("old tool", &["v1.0.0", "latest"]);

    let step = publish_after_foreign_predecessor(&registry, &images, Some("1.0.0"));
    assert_eq!(
        step,
        AssetStep::Kept(format!("points to {foreign} without a version annotation"))
    );
    assert_eq!(registry.tag("latest"), Some(foreign));
}

#[test]
fn an_alias_is_kept_without_a_trusted_predecessor() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let foreign = registry.push_foreign("old tool", &["1.0.0", "latest"]);

    let step = publish_after_foreign_predecessor(&registry, &images, None);
    assert_eq!(
        step,
        AssetStep::Kept(format!("points to {foreign} without a version annotation"))
    );
    assert_eq!(registry.tag("latest"), Some(foreign));
}

#[test]
fn foreign_aliases_are_found_before_anything_is_written() {
    let registry = MockRegistry::start();
    let images = Images::new("hello");
    let repository = registry.repository();
    registry
        .publisher(images.platforms(), &["{version}"], &["1"])
        .publish(&release("1.0.0"), &Context::detached())
        .unwrap();
    let predecessor = registry.push_foreign("old tool", &["1.0.0-old", "latest"]);
    let foreign = registry.push_foreign("hand-pushed", &["stable"]);
    let writes = registry.writes();

    let strings = |values: &[&str]| {
        values
            .iter()
            .map(|value| (*value).to_owned())
            .collect::<Vec<_>>()
    };
    let tags = strings(&["{version}", "{version}-old"]);
    let aliases = strings(&["1", "latest", "stable", "edge"]);
    registry.state.lock().unwrap().public = true;
    let client = registry.anonymous_client();
    let found = |version: &str, predecessor: Option<&Version>| {
        foreign_aliases(
            &client,
            &repository,
            &tags,
            &aliases,
            &Version::parse(version).unwrap(),
            predecessor,
        )
        .unwrap()
    };

    // Without a trusted predecessor, both foreign aliases are kept; Presswerk's own `1` and the
    // missing `edge` are no concern.
    assert_eq!(
        found("1.0.1", None),
        vec![
            ForeignAlias {
                reference: format!("{repository}:latest"),
                digest: predecessor.clone(),
                predecessor_tag: None,
            },
            ForeignAlias {
                reference: format!("{repository}:stable"),
                digest: foreign.clone(),
                predecessor_tag: None,
            },
        ]
    );
    // The trusted predecessor's tag names the alias that is taken over.
    assert_eq!(
        found("1.0.1", Some(&Version::new(1, 0, 0)))[0].predecessor_tag,
        Some("1.0.0-old".into())
    );
    // A pre-release moves no alias.
    assert_eq!(found("1.0.1-rc.1", None), Vec::new());
    assert_eq!(registry.writes(), writes, "nothing is written");
}

#[test]
fn only_unset_credentials_of_a_private_repository_are_missing() {
    let mut publisher = OciImageDeclaration {
        repository: "ghcr.io/owner/project".into(),
        platforms: [("linux/amd64".into(), "/nix/store/abc-image.tar.gz".into())].into(),
        tags: vec!["{version}".into()],
        aliases: vec!["latest".into()],
        public: false,
        compression: Compression::default(),
        username: Credential::env("REGISTRY_USERNAME"),
        password: Credential::env("REGISTRY_TOKEN"),
    };
    let set = |names: &'static [&'static str]| {
        move |name: &str| {
            names
                .contains(&name)
                .then(|| if name == "REGISTRY_TOKEN" { "" } else { "set" }.to_owned())
        }
    };

    assert_eq!(
        missing_credentials(&publisher, set(&[])),
        ["REGISTRY_USERNAME", "REGISTRY_TOKEN"]
    );
    // An empty variable counts as unset.
    assert_eq!(
        missing_credentials(&publisher, set(&["REGISTRY_USERNAME", "REGISTRY_TOKEN"])),
        ["REGISTRY_TOKEN"]
    );
    publisher.username = Credential::Value("oauth2accesstoken".into());
    assert_eq!(
        missing_credentials(&publisher, set(&[])),
        ["REGISTRY_TOKEN"]
    );
    publisher.public = true;
    assert!(missing_credentials(&publisher, set(&[])).is_empty());
}

#[test]
fn json_files_are_bounded_in_size_and_in_all() {
    let directory = tempfile::tempdir().unwrap();
    // A PAX size overrides the header's own size.
    let mut builder = tar::Builder::new(Vec::new());
    let large = vec![b' '; (16 << 20) + 1];
    builder
        .append_pax_extensions([("size", large.len().to_string().as_bytes())])
        .unwrap();
    let mut header = tar::Header::new_ustar();
    header.set_size(0);
    header.set_mode(0o644);
    header.set_path("manifest.json").unwrap();
    header.set_cksum();
    builder.append(&header, large.as_slice()).unwrap();
    let path = write(directory.path(), "pax.tar", &builder.into_inner().unwrap());
    let error = convert("linux/amd64", &path, Compression::default())
        .err()
        .unwrap();
    assert!(error.contains("larger than 16 MiB"), "{error}");

    // Hard links share a JSON file instead of copying it, and distinct JSON files count together.
    let mut builder = tar::Builder::new(Vec::new());
    let padding = vec![b' '; 9 << 20];
    append(&mut builder, "first.json", &padding);
    for index in 0..100 {
        append_link(
            &mut builder,
            tar::EntryType::Link,
            &format!("link-{index}.json"),
            "first.json",
        );
    }
    let shared = builder.into_inner().unwrap();
    let path = write(directory.path(), "shared.tar", &shared);
    let error = convert("linux/amd64", &path, Compression::default())
        .err()
        .unwrap();
    assert!(error.contains("no readable manifest.json"), "{error}");

    let mut builder = tar::Builder::new(Vec::new());
    append(&mut builder, "first.json", &padding);
    append(&mut builder, "second.json", &padding);
    let path = write(
        directory.path(),
        "distinct.tar",
        &builder.into_inner().unwrap(),
    );
    let error = convert("linux/amd64", &path, Compression::default())
        .err()
        .unwrap();
    assert!(error.contains("larger than 16 MiB"), "{error}");
}

#[test]
fn configs_and_layers_are_told_apart_by_their_json_names() {
    let directory = tempfile::tempdir().unwrap();
    let layer = tar(&[("etc/greeting", b"hello")]);
    let config = serde_json::to_vec(&json!({ "architecture": "amd64", "os": "linux" })).unwrap();
    for (config_name, layer_name, expected) in [
        ("config", "layer.tar", "config must be a .json file"),
        (
            "config.json",
            "layer.json",
            "layer.json must not be a .json file",
        ),
    ] {
        let manifest =
            serde_json::to_vec(&json!([{ "Config": config_name, "Layers": [layer_name] }]))
                .unwrap();
        let path = write(
            directory.path(),
            "image.tar",
            &tar(&[
                ("manifest.json", &manifest),
                (config_name, &config),
                (layer_name, &layer),
            ]),
        );
        let error = convert("linux/amd64", &path, Compression::default())
            .err()
            .unwrap();
        assert!(error.contains(expected), "{error}");
    }
}
