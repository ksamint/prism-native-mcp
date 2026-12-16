//! A separate, export-only compatibility boundary. Never edit the supplied archive.
use anyhow::{Context, Result, bail, ensure};
use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    tool, tool_handler, tool_router,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use zip::ZipArchive;

const APP: &str = "/Applications/Prism 11.app";
const BUILD: &str = "110337";
const LIMIT: u64 = 16 << 20;
type Project = ZipArchive<File>;

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Source {
    /// File name under the configured trusted directory, never a path.
    name: String,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Column {
    label: String,
    values: Vec<f64>,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Plot {
    title: String,
    y_axis: String,
    columns: Vec<Column>,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Request {
    /// Exact trusted project file name.
    name: String,
    /// SHA-256 returned by prism11_inspect.
    sha256: String,
    /// Omit to export the saved graphs. Requires a clean single-table Column scatter template.
    plot: Option<Plot>,
}
fn digest(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}
fn file_hash(path: &Path) -> Result<String> {
    let mut f = File::open(path)?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h)?;
    Ok(format!("{:x}", h.finalize()))
}
fn source(root: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        name.ends_with(".prism")
            && !name.starts_with('.')
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || "-_. ".contains(c)),
        "Expected a project file name"
    );
    let path = root.join(name);
    let m = path.symlink_metadata()?;
    ensure!(
        m.is_file() && m.len() <= 512 << 20,
        "Expected a regular archive up to 512 MiB"
    );
    Ok(path)
}
fn member(z: &mut Project, key: &str) -> Result<Vec<u8>> {
    let mut data = vec![];
    let mut item = z.by_name(key)?;
    ensure!(item.size() <= LIMIT, "Oversized project metadata");
    (&mut item).take(LIMIT + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= LIMIT, "Decompression limit exceeded");
    Ok(data)
}
fn read(z: &mut Project, key: &str) -> Result<Value> {
    Ok(serde_json::from_slice(&member(z, key)?)?)
}
fn graphs(z: &mut Project) -> Result<Vec<Value>> {
    let doc = read(z, "document.json")?;
    let ids = doc["sheets"]["graphs"]
        .as_array()
        .context("Project has no graphs")?;
    ensure!((1..=64).contains(&ids.len()), "Expected 1 to 64 graphs");
    ids.iter()
        .map(|id| {
            let key = id.as_str().context("Invalid graph ID")?;
            let g = read(z, &format!("graphs/{key}/sheet.json"))?;
            ensure!(g["uid"] == *id, "Graph ID mismatch");
            Ok(json!({"id":key,"title":g["title"],"inputs":g["inputDataSets"]}))
        })
        .collect()
}
fn inspect(path: &Path) -> Result<Value> {
    let mut z = Project::new(File::open(path)?)?;
    Ok(json!({"sha256":file_hash(path)?,"graphs":graphs(&mut z)?}))
}
fn column_table(z: &mut Project) -> Result<Value> {
    let doc = read(z, "document.json")?;
    let s = &doc["sheets"];
    let data = s["data"].as_array().context("No table")?;
    ensure!(
        data.len() == 1
            && ["analyses", "layouts"]
                .iter()
                .all(|k| s[k].as_array().is_none_or(Vec::is_empty)),
        "Use a clean one-table template without analyses or layouts"
    );
    let g = graphs(z)?;
    let id = data[0].as_str().context("Missing table ID")?;
    let t = read(z, &format!("data/sheets/{id}/sheet.json"))?["table"].take();
    ensure!(
        t["format"] == "column"
            && t["dataFormat"] == "y_single"
            && g.len() == 1
            && t["dataSets"].is_array()
            && g[0]["inputs"] == t["dataSets"],
        "Expected a single Column graph linked to all data sets"
    );
    Ok(t)
}
fn safe_text(v: &str) -> bool {
    !v.trim().is_empty()
        && v.len() <= 96
        && v.trim() == v
        && !v.starts_with(['=', '+', '-', '@'])
        && v.chars()
            .all(|c| c.is_alphanumeric() || " ._()+-/".contains(c))
}
fn csv(p: &Plot) -> Result<String> {
    ensure!(
        safe_text(&p.title) && safe_text(&p.y_axis),
        "Invalid title or axis"
    );
    ensure!(
        (2..=12).contains(&p.columns.len()),
        "Expected 2 to 12 columns"
    );
    let mut names = Vec::new();
    for c in &p.columns {
        ensure!(
            safe_text(&c.label) && !names.contains(&c.label.as_str()),
            "Invalid or repeated label"
        );
        ensure!(
            (1..=10000).contains(&c.values.len()) && c.values.iter().all(|v| v.is_finite()),
            "Invalid observations"
        );
        names.push(c.label.as_str());
    }
    let mut s = names.join(",") + "\n";
    for i in 0..p.columns.iter().map(|c| c.values.len()).max().unwrap() {
        s.push_str(
            &p.columns
                .iter()
                .map(|c| c.values.get(i).map(ToString::to_string).unwrap_or_default())
                .collect::<Vec<_>>()
                .join(","),
        );
        s.push('\n');
    }
    Ok(s)
}
fn verify_table(z: &mut Project, p: &Plot) -> Result<()> {
    let t = column_table(z)?;
    let ids = t["dataSets"].as_array().context("Missing dataset IDs")?;
    ensure!(ids.len() == p.columns.len(), "Data set count changed");
    for (id, c) in ids.iter().zip(&p.columns) {
        let key = id.as_str().context("Invalid data set ID")?;
        ensure!(
            read(z, &format!("data/sets/{key}.json"))?["title"] == c.label,
            "Label/order changed"
        );
    }
    let key = t["uid"].as_str().context("Missing table ID")?;
    let bytes = member(z, &format!("data/tables/{key}/data.csv"))?;
    let rows = std::str::from_utf8(&bytes)?.lines().collect::<Vec<_>>();
    ensure!(
        rows.len() == p.columns.iter().map(|c| c.values.len()).max().unwrap(),
        "Row count changed"
    );
    for (i, row) in rows.iter().enumerate() {
        let fields = row.split(',').collect::<Vec<_>>();
        ensure!(fields.len() == p.columns.len(), "Unexpected CSV shape");
        for (v, c) in fields.iter().zip(&p.columns) {
            match c.values.get(i) {
                None => ensure!(v.is_empty(), "Missing value filled"),
                Some(x) => ensure!(
                    (v.parse::<f64>()? - x).abs() <= x.abs() * 1e-12,
                    "Observation changed in row {}",
                    i + 1
                ),
            }
        }
    }
    Ok(())
}
fn check_build() -> Result<()> {
    ensure!(cfg!(target_os = "macos"), "macOS required");
    for (key, value) in [
        ("CFBundleIdentifier", "com.GraphPad.Prism"),
        ("CFBundleShortVersionString", "11.2.0"),
        ("CFBundleVersion", BUILD),
    ] {
        let cmd = Command::new("/usr/bin/plutil")
            .args([
                "-extract",
                key,
                "raw",
                &format!("{APP}/Contents/Info.plist"),
            ])
            .output()?;
        ensure!(
            cmd.status.success() && String::from_utf8_lossy(&cmd.stdout).trim() == value,
            "Requires Prism 11.2.0 build {BUILD}"
        );
    }
    Ok(())
}
fn script(dir: &Path, n: usize, plot: Option<&Plot>, marker: &str) -> Result<String> {
    let d = dir.to_str().context("Invalid working directory")?;
    ensure!(
        d.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c)),
        "Unsafe staging path"
    );
    let mut lines = vec!["CreateLog".to_owned(), format!("Open \"{d}/input.prism\"")];
    if let Some(p) = plot {
        csv(p)?;
        lines.extend([
            "GoTo D, 1".into(),
            "ClearTable".into(),
            format!("Import \"{d}/columns.csv\", 1, 1"),
            format!("SetSheetTitle \"{}\"", p.title),
            "GoTo G, 1".into(),
            format!("SetSheetTitle \"{}\"", p.title),
            format!("SetGraphTitle \"{}\"", p.title),
            format!("SetAxisTitle Y \"{}\"", p.y_axis),
        ]);
        let points = p.columns.iter().flat_map(|c| c.values.iter().copied());
        let low = points.clone().fold(0.0_f64, f64::min);
        let high = points.fold(0.0_f64, f64::max);
        let span = high - low;
        if span > 0.0 {
            let unit = 10_f64.powf((span / 4.0).log10().floor());
            let step = [1., 2., 2.5, 5., 10.]
                .into_iter()
                .map(|k| k * unit)
                .find(|step| *step >= span / 5.)
                .context("Unsupported dynamic range")?;
            let lo = (low * 1.07 / step).floor() * step;
            let hi = (high * 1.07 / step).ceil() * step;
            ensure!(
                lo.is_finite() && hi.is_finite() && step.is_finite() && step > 0.,
                "Unsupported axis limits"
            );
            lines.extend([
                format!("SetAxisLimits Y bottom {lo}"),
                format!("SetAxisLimits Y top {hi}"),
                format!("SetAxisLimits Y interval {step}"),
            ]);
        }
    }
    for i in 1..=n {
        lines.extend([
            format!("GoTo G, {i}"),
            format!("ExportPDF \"{d}/graph-{i}.pdf\""),
            format!("ExportPNG \"{d}/graph-{i}.png\" 600"),
        ]);
    }
    lines.extend([
        format!("Save \"{d}/output.prism\""),
        "Close".into(),
        format!("OpenOutput \"{d}/done.txt\""),
        format!("WText \"{marker}\""),
        "CloseOutput".into(),
    ]);
    Ok(lines.join("\n") + "\n")
}
fn finished(log: &[u8]) -> bool {
    let ascii = log.iter().filter(|b| **b != 0).copied().collect::<Vec<_>>();
    String::from_utf8_lossy(&ascii)
        .trim_end()
        .ends_with("COMPLETE! No Errors.")
}
fn ok_signature(data: &[u8], ext: &str) -> bool {
    match ext {
        "pdf" => data.starts_with(b"%PDF-") && data.windows(5).any(|s| s == b"%%EOF"),
        "png" => data.starts_with(b"\x89PNG\r\n\x1a\n") && data.ends_with(b"IEND\xaeB`\x82"),
        _ => false,
    }
}
fn render(root: &Path, q: Request) -> Result<Value> {
    let path = source(root, &q.name)?;
    check_build()?;
    let ctl = PathBuf::from(std::env::var_os("HOME").context("HOME required")?)
        .join("Library/Application Support/PrismMCP-Control");
    fs::create_dir_all(&ctl)?;
    let lock = File::options()
        .create(true)
        .append(true)
        .open(ctl.join("prism.lock"))?;
    lock.try_lock()
        .context("Another native operation is running")?;
    let guard = ctl.join("inflight.json");
    ensure!(!guard.try_exists()?, "Native recovery required");
    let tmp = tempfile::Builder::new()
        .prefix("prism-export-")
        .tempdir_in("/private/tmp")?;
    let dir = tmp.path();
    let input = dir.join("input.prism");
    fs::copy(&path, &input)?;
    ensure!(file_hash(&input)? == q.sha256, "Source hash changed");
    let mut z = Project::new(File::open(&input)?)?;
    let original = graphs(&mut z)?;
    let n = original.len();
    if let Some(p) = &q.plot {
        column_table(&mut z)?;
        fs::write(dir.join("columns.csv"), csv(p)?)?;
    }
    drop(z);
    let id = dir.file_name().unwrap().to_str().unwrap().to_owned();
    let script_path = dir.join("run.pzc");
    let body = script(dir, n, q.plot.as_ref(), &id)?;
    fs::write(&script_path, &body)?;
    let checkpoint = json!({"kind":"export11","directory":dir,"script_sha256":digest(body.as_bytes()),"run_id":id});
    let checkpoint = checkpoint.to_string();
    let mut record = File::create_new(&guard)?;
    let dir = tmp.keep();
    record.write_all(checkpoint.as_bytes())?;
    record.sync_all()?;
    let start = Instant::now();
    let status = Command::new("/usr/bin/open")
        .args(["-a", APP])
        .arg(script_path)
        .status()?;
    ensure!(status.success(), "Prism launch failed, inspect {id}");
    loop {
        let done = fs::read_to_string(dir.join("done.txt")).unwrap_or_default();
        let log = fs::read(dir.join("run.log")).unwrap_or_default();
        if done.trim() == id && finished(&log) {
            break;
        }
        if start.elapsed() > Duration::from_secs(90) || log.windows(8).any(|s| s == b"PROBLEM!") {
            bail!("Uncertain completion. Inspect run {id} before recovery")
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    ensure!(
        fs::read_to_string(&guard)? == checkpoint,
        "Operation checkpoint changed"
    );
    fs::remove_file(guard)?;
    let out = dir.join("output.prism");
    let mut z = Project::new(File::open(&out)?)?;
    let saved = graphs(&mut z)?;
    ensure!(saved.len() == n, "Graph count changed");
    if let Some(p) = &q.plot {
        verify_table(&mut z, p)?;
    } else {
        ensure!(saved == original, "Graph order or bindings changed");
    }
    let mut files = vec![];
    for i in 1..=n {
        for ext in ["pdf", "png"] {
            let f = format!("graph-{i}.{ext}");
            let b = fs::read(dir.join(&f))?;
            ensure!(ok_signature(&b, ext), "Invalid {ext} output");
            files.push(json!({"name":f,"sha256":digest(&b)}));
        }
    }
    ensure!(
        file_hash(&path)? == q.sha256,
        "Source changed during export"
    );
    let manifest = json!({"directory":dir,"source_sha256":q.sha256,"project_sha256":file_hash(&out)?,"graphs":saved,"files":files,"build":BUILD,"columns_verified":q.plot.is_some()});
    fs::write(
        dir.join("verified.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    Ok(manifest)
}
#[derive(Clone)]
struct Server {
    root: PathBuf,
    tool_router: ToolRouter<Self>,
}
#[tool_handler(router = self.tool_router)]
impl ServerHandler for Server {}
fn reply(r: Result<Value>) -> Result<String, rmcp::ErrorData> {
    r.map(|v| v.to_string())
        .map_err(|e| rmcp::ErrorData::internal_error(format!("{e:#}"), None))
}
#[tool_router]
impl Server {
    /// Read ordered graph names, bindings and SHA-256 without launching Prism.
    #[tool]
    async fn prism11_inspect(
        &self,
        Parameters(q): Parameters<Source>,
    ) -> Result<String, rmcp::ErrorData> {
        reply(source(&self.root, &q.name).and_then(|p| inspect(&p)))
    }
    /// Export all graphs from an isolated project copy, or render verified Column observations through a trusted scatter template.
    #[tool]
    async fn prism11_render(
        &self,
        Parameters(q): Parameters<Request>,
    ) -> Result<String, rmcp::ErrorData> {
        let root = self.root.clone();
        reply(
            tokio::task::spawn_blocking(move || render(&root, q))
                .await
                .unwrap_or_else(|e| Err(e.into())),
        )
    }
}
#[tokio::main]
async fn main() -> Result<()> {
    let root = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .context("Specify a trusted project directory")?,
    )
    .canonicalize()?;
    ensure!(root.is_dir(), "Trusted directory required");
    let server = Server {
        root,
        tool_router: Server::tool_router(),
    };
    server
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Plot {
        Plot {
            title: "Synthetic".into(),
            y_axis: "Value".into(),
            columns: vec![
                Column {
                    label: "A".into(),
                    values: vec![1., 2.],
                },
                Column {
                    label: "B".into(),
                    values: vec![3.],
                },
            ],
        }
    }

    #[test]
    fn preserves_order_and_ragged_endings() {
        assert_eq!(csv(&sample()).unwrap(), "A,B\n1,3\n2,\n");
    }
    #[test]
    fn refuses_command_text_and_invalid_columns() {
        for s in ["GoTo\nClose", "\"", "=1+2", "%X", "A,B", "@fn", "a\rb", ""] {
            let mut p = sample();
            p.columns[0].label = s.into();
            assert!(csv(&p).is_err());
        }
        let mut p = sample();
        p.columns[0].values[0] = f64::NAN;
        assert!(csv(&p).is_err());
        p = sample();
        p.columns[1].label = "A".into();
        assert!(csv(&p).is_err());
    }
    #[test]
    fn blocks_path_escape_and_symlinks() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("input.prism");
        fs::write(&path, b"stub").unwrap();
        assert_eq!(source(d.path(), "input.prism").unwrap(), path);
        assert!(source(d.path(), "../input.prism").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&path, d.path().join("link.prism")).unwrap();
            assert!(source(d.path(), "link.prism").is_err());
        }
    }
    #[test]
    fn saved_graphs_export_in_one_dispatch() {
        let s = script(Path::new("/tmp/work"), 3, None, "test").unwrap();
        assert_eq!(s.matches("ExportPDF").count(), 3);
        assert_eq!(s.matches("ExportPNG").count(), 3);
        assert_eq!(s.matches("Open \"").count(), 1);
        assert!(!s.contains("ClearTable"));
        assert!(s.find("Close\n").unwrap() < s.find("WText").unwrap());
    }
    #[test]
    fn requires_terminal_success_and_checks_signatures() {
        assert!(finished(b"COMPLETE! No Errors.\n"));
        assert!(!finished(b"not COMPLETE!"));
        assert!(!ok_signature(b"%PDF-1.7", "pdf"));
        assert!(!ok_signature(b"\x89PNG", "png"));
    }
    #[test]
    fn checks_native_data_and_bindings() {
        let mut f = tempfile::tempfile().unwrap();
        {
            let mut z = zip::ZipWriter::new(&mut f);
            for (key, s) in [
                (
                    "document.json",
                    r#"{"sheets":{"data":["D"],"graphs":["G"]}}"#,
                ),
                (
                    "data/sheets/D/sheet.json",
                    r#"{"table":{"uid":"T","format":"column","dataFormat":"y_single","dataSets":["x","y"]}}"#,
                ),
                (
                    "graphs/G/sheet.json",
                    r#"{"uid":"G","inputDataSets":["x","y"]}"#,
                ),
                ("data/sets/x.json", r#"{"title":"A"}"#),
                ("data/sets/y.json", r#"{"title":"B"}"#),
                ("data/tables/T/data.csv", "1,3\n2,\n"),
            ] {
                z.start_file(key, zip::write::SimpleFileOptions::default())
                    .unwrap();
                z.write_all(s.as_bytes()).unwrap();
            }
            z.finish().unwrap();
        }
        let mut z = Project::new(f).unwrap();
        let mut p = sample();
        verify_table(&mut z, &p).unwrap();
        p.columns[0].values[0] = 0.;
        assert!(verify_table(&mut z, &p).is_err());
        p = sample();
        p.columns.swap(0, 1);
        assert!(verify_table(&mut z, &p).is_err());
    }
}
