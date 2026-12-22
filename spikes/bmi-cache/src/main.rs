//! THROWAWAY SPIKE. Question: does keying a BMI by source + headers + compiler + flags + the *content* of the BMIs it
//! imports let a second checkout compile nothing, and an edit rebuild only what it must?
//!
//! usage: bmi-cache-spike <spike.json> <root> <cache-dir> [jobs]     prints one JSON report on stdout
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, exit};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

#[derive(Deserialize)]
struct Spec {
    compiler: String,
    scanner: String,
    flags: Vec<String>,
    configs: BTreeMap<String, Vec<String>>,
    sources: Vec<String>,
}

/// What a scan learns. `deps` is every file the preprocessor read, with its content hash at the time.
#[derive(Clone, Serialize, Deserialize)]
struct Scan {
    deps: Vec<(String, String)>,
    provides: Option<String>,
    requires: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Outputs {
    obj: String,
    bmi: Option<String>,
}

type Res<T> = Result<T, String>;

struct Cache {
    dir: PathBuf,
    seq: AtomicU64,
}

impl Cache {
    fn tmp(&self) -> PathBuf {
        let n = self.seq.fetch_add(1, Ordering::Relaxed);
        self.dir.join("tmp").join(format!("{}-{n}", std::process::id()))
    }
    /// Readers see a whole file or none: write aside, then rename.
    fn put(&self, kind: &str, key: &str, bytes: &[u8]) -> Res<()> {
        let tmp = self.tmp();
        fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        fs::rename(&tmp, self.dir.join(kind).join(key)).map_err(|e| e.to_string())
    }
    fn get(&self, kind: &str, key: &str) -> Option<Vec<u8>> {
        fs::read(self.dir.join(kind).join(key)).ok()
    }
    fn store_file(&self, path: &Path) -> Res<String> {
        let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let hash = blake3::hash(&bytes).to_hex().to_string();
        if !self.dir.join("cas").join(&hash).exists() {
            self.put("cas", &hash, &bytes)?;
        }
        Ok(hash)
    }
}

struct Ctx {
    spec: Spec,
    root: PathBuf,
    cache: Cache,
    compiler_id: String,
    hashes: Mutex<HashMap<String, String>>,
    scans_run: AtomicUsize,
    compiled: Mutex<Vec<String>>,
}

fn key(parts: &[&str]) -> String {
    let mut h = blake3::Hasher::new();
    for p in parts {
        h.update(&(p.len() as u64).to_le_bytes()); // length-prefixed: no two part lists collide
        h.update(p.as_bytes());
    }
    h.finalize().to_hex().to_string()
}

impl Ctx {
    /// Content hash of a source file, once per run. Sources are assumed still while a build runs.
    fn hash(&self, path: &str) -> Option<String> {
        if let Some(h) = self.hashes.lock().unwrap().get(path) {
            return Some(h.clone());
        }
        let h = blake3::hash(&fs::read(self.root.join(path)).ok()?).to_hex().to_string();
        self.hashes.lock().unwrap().insert(path.into(), h.clone());
        Some(h)
    }

    fn flags(&self, config: &str) -> Vec<String> {
        self.spec.flags.iter().chain(&self.spec.configs[config]).cloned().collect()
    }

    fn run(&self, program: &str, args: &[String]) -> Res<Vec<u8>> {
        // cwd = root and every project path relative: this is what makes outputs identical across checkouts.
        let out = Command::new(program).args(args).current_dir(&self.root).output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!("{program} {}\n{}", args.join(" "), String::from_utf8_lossy(&out.stderr)));
        }
        Ok(out.stdout)
    }

    fn scan(&self, config: &str, src: &str) -> Res<Scan> {
        let flags = self.flags(config);
        let own = self.hash(src).ok_or(format!("no source {src}"))?;
        let k = key(&["scan1", &self.compiler_id, &flags.join("\0"), src, &own]);
        // One key can have several entries: same source, different header contents.
        let mut known: Vec<Scan> =
            self.cache.get("scan", &k).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        if let Some(hit) = known.iter().find(|s| s.deps.iter().all(|(p, h)| self.hash(p).as_ref() == Some(h))) {
            return Ok(hit.clone());
        }
        self.scans_run.fetch_add(1, Ordering::Relaxed);
        let depfile = self.cache.tmp();
        let mut args = vec!["-format=p1689".into(), "--".into(), self.spec.compiler.clone()];
        args.extend(flags);
        args.extend(["-c", src, "-o", "scan.o", "-MD", "-MT", "scan.o", "-MF"].map(String::from));
        args.push(depfile.to_str().unwrap().into());
        let json: serde_json::Value =
            serde_json::from_slice(&self.run(&self.spec.scanner, &args)?).map_err(|e| e.to_string())?;
        let rule = &json["rules"][0];
        let names = |v: &serde_json::Value| -> Vec<String> {
            v.as_array().into_iter().flatten().map(|r| r["logical-name"].as_str().unwrap().to_string()).collect()
        };
        let text = fs::read_to_string(&depfile).map_err(|e| e.to_string())?;
        let _ = fs::remove_file(&depfile);
        let mut deps = Vec::new();
        for p in text.replace("\\\n", " ").split_once(':').ok_or("bad depfile")?.1.split_whitespace() {
            deps.push((p.to_string(), self.hash(p).ok_or(format!("scan of {src} read missing {p}"))?));
        }
        deps.sort();
        deps.dedup();
        let scan = Scan { deps, provides: names(&rule["provides"]).pop(), requires: names(&rule["requires"]) };
        known.push(scan.clone());
        self.cache.put("scan", &k, &serde_json::to_vec(&known).unwrap())?;
        Ok(scan)
    }

    /// Put a cached blob at `rel`, unless it is there already. Replaced by rename, so no reader sees half of it.
    fn materialise(&self, blob: &str, rel: &str) -> Res<()> {
        let dst = self.root.join(rel);
        if fs::read(&dst).is_ok_and(|b| blake3::hash(&b).to_hex().as_str() == blob) {
            return Ok(());
        }
        fs::create_dir_all(dst.parent().unwrap()).map_err(|e| e.to_string())?;
        let tmp = dst.with_extension(format!("tmp{}", self.cache.seq.fetch_add(1, Ordering::Relaxed)));
        fs::copy(self.cache.dir.join("cas").join(blob), &tmp).map_err(|e| format!("cas {blob}: {e}"))?;
        fs::rename(&tmp, &dst).map_err(|e| e.to_string())
    }

    /// `imports`: every module reached, name -> BMI content hash. Hashing the content, not the key that made it, is what
    /// stops a rebuild when an interface recompiles to the same BMI.
    fn compile(&self, config: &str, src: &str, scan: &Scan, imports: &BTreeMap<String, String>) -> Res<Outputs> {
        let mut args = self.flags(config);
        args.extend(["-c".into(), src.into()]);
        args.extend(imports.keys().map(|m| format!("-fmodule-file={m}={}", bmi_path(config, m))));
        let inputs = serde_json::to_string(&(&scan.deps, imports, &scan.provides)).unwrap();
        let k = key(&["compile1", &self.compiler_id, &args.join("\0"), &inputs]);
        let obj = obj_path(config, src);
        let cached = self.cache.get("action", &k).and_then(|b| serde_json::from_slice::<Outputs>(&b).ok());
        let out = match cached {
            Some(o) => o,
            None => {
                self.compiled.lock().unwrap().push(format!("{config}:{src}"));
                // Compile to scratch names; only finished outputs are ever published.
                let n = self.cache.seq.fetch_add(1, Ordering::Relaxed);
                let scratch = format!("out/scratch/{}-{n}", std::process::id());
                fs::create_dir_all(self.root.join(&scratch)).map_err(|e| e.to_string())?;
                let (o, b) = (format!("{scratch}/o"), format!("{scratch}/b"));
                args.extend(["-o".into(), o.clone()]);
                if scan.provides.is_some() {
                    args.push(format!("-fmodule-output={b}"));
                }
                self.run(&self.spec.compiler, &args)?;
                let made = Outputs {
                    obj: self.cache.store_file(&self.root.join(&o))?,
                    bmi: scan.provides.as_ref().map(|_| self.cache.store_file(&self.root.join(&b))).transpose()?,
                };
                let _ = fs::remove_dir_all(self.root.join(&scratch));
                self.cache.put("action", &k, &serde_json::to_vec(&made).unwrap())?;
                made
            }
        };
        self.materialise(&out.obj, &obj)?;
        if let (Some(m), Some(b)) = (&scan.provides, &out.bmi) {
            self.materialise(b, &bmi_path(config, m))?;
        }
        Ok(out)
    }
}

fn bmi_path(config: &str, module: &str) -> String {
    format!("out/{config}/bmi/{}.pcm", module.replace(':', "-"))
}
fn obj_path(config: &str, src: &str) -> String {
    format!("out/{config}/obj/{src}.o")
}

struct Node {
    config: String,
    src: String,
    scan: Scan,
    direct: Vec<usize>,
}

/// Run `f` over 0..n on `jobs` threads as `ready` allows; stop at the first error.
fn schedule<F>(n: usize, jobs: usize, deps: &[Vec<usize>], f: F) -> Res<()>
where
    F: Fn(usize) -> Res<()> + Sync,
{
    struct S {
        waiting: Vec<usize>,
        ready: Vec<usize>,
        left: usize,
        error: Option<String>,
    }
    let mut users = vec![vec![]; n];
    for (i, d) in deps.iter().enumerate() {
        d.iter().for_each(|&j| users[j].push(i));
    }
    let waiting: Vec<usize> = deps.iter().map(Vec::len).collect();
    let ready = (0..n).filter(|&i| waiting[i] == 0).collect();
    let state = Mutex::new(S { waiting, ready, left: n, error: None });
    let wake = Condvar::new();
    let running = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| {
                loop {
                    let i = {
                        let mut s = state.lock().unwrap();
                        loop {
                            if s.left == 0 || s.error.is_some() {
                                return;
                            }
                            if let Some(i) = s.ready.pop() {
                                running.fetch_add(1, Ordering::SeqCst);
                                break i;
                            }
                            if running.load(Ordering::SeqCst) == 0 {
                                s.error = Some("import cycle".into());
                                wake.notify_all();
                                return;
                            }
                            s = wake.wait(s).unwrap();
                        }
                    };
                    let r = f(i);
                    let mut s = state.lock().unwrap();
                    running.fetch_sub(1, Ordering::SeqCst);
                    match r {
                        Err(e) => s.error = s.error.take().or(Some(e)),
                        Ok(()) => {
                            s.left -= 1;
                            for &u in &users[i] {
                                s.waiting[u] -= 1;
                                if s.waiting[u] == 0 {
                                    s.ready.push(u);
                                }
                            }
                        }
                    }
                    wake.notify_all();
                }
            });
        }
    });
    state.into_inner().unwrap().error.map_or(Ok(()), Err)
}

fn build() -> Res<serde_json::Value> {
    let argv: Vec<String> = std::env::args().collect();
    let started = std::time::Instant::now();
    let spec: Spec = serde_json::from_slice(&fs::read(&argv[1]).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let root = fs::canonicalize(&argv[2]).map_err(|e| e.to_string())?;
    let dir = PathBuf::from(&argv[3]);
    let jobs = argv.get(4).map_or(8, |j| j.parse().unwrap());
    for d in ["cas", "action", "scan", "tmp"] {
        fs::create_dir_all(dir.join(d)).map_err(|e| e.to_string())?;
    }
    let dir = fs::canonicalize(dir).map_err(|e| e.to_string())?;
    let compiler_id = key(&[&spec.compiler, blake3::hash(&fs::read(&spec.compiler).map_err(|e| e.to_string())?).to_hex().as_str()]);
    let ctx = Ctx {
        spec,
        root,
        cache: Cache { dir, seq: AtomicU64::new(0) },
        compiler_id,
        hashes: Default::default(),
        scans_run: AtomicUsize::new(0),
        compiled: Default::default(),
    };

    let units: Vec<(String, String)> = ctx.spec.configs.keys()
        .flat_map(|c| ctx.spec.sources.iter().map(move |s| (c.clone(), s.clone()))).collect();
    let scans: Vec<Mutex<Option<Scan>>> = units.iter().map(|_| Mutex::new(None)).collect();
    schedule(units.len(), jobs, &vec![vec![]; units.len()], |i| {
        *scans[i].lock().unwrap() = Some(ctx.scan(&units[i].0, &units[i].1)?);
        Ok(())
    })?;

    let mut nodes: Vec<Node> = units.into_iter().zip(scans)
        .map(|((config, src), s)| Node { config, src, scan: s.into_inner().unwrap().unwrap(), direct: vec![] }).collect();
    let mut provider: HashMap<(String, String), usize> = HashMap::new();
    for (i, n) in nodes.iter().enumerate() {
        if let Some(m) = &n.scan.provides {
            if let Some(j) = provider.insert((n.config.clone(), m.clone()), i) {
                return Err(format!("{m} provided by {} and {}", nodes[j].src, n.src));
            }
        }
    }
    for n in &mut nodes {
        for m in &n.scan.requires {
            n.direct.push(*provider.get(&(n.config.clone(), m.clone())).ok_or(format!("{} imports unknown {m}", n.src))?);
        }
    }
    let deps: Vec<Vec<usize>> = nodes.iter().map(|n| n.direct.iter().copied().collect::<BTreeSet<_>>().into_iter().collect()).collect();
    // For each finished node: its own module and everything it reaches, name -> BMI hash.
    let reach: Vec<Mutex<BTreeMap<String, String>>> = nodes.iter().map(|_| Default::default()).collect();
    schedule(nodes.len(), jobs, &deps, |i| {
        let n = &nodes[i];
        let mut imports = BTreeMap::new();
        for &d in &deps[i] {
            imports.extend(reach[d].lock().unwrap().clone());
        }
        let out = ctx.compile(&n.config, &n.src, &n.scan, &imports)?;
        if let (Some(m), Some(b)) = (&n.scan.provides, out.bmi) {
            imports.insert(m.clone(), b);
        }
        *reach[i].lock().unwrap() = imports;
        Ok(())
    })?;
    let mut compiled = ctx.compiled.into_inner().unwrap();
    compiled.sort();
    Ok(serde_json::json!({"units": nodes.len(), "scans": ctx.scans_run.into_inner(), "compiles": compiled.len(),
        "ms": started.elapsed().as_millis() as u64, "compiled": compiled}))
}

fn main() {
    match build() {
        Ok(report) => println!("{report}"),
        Err(e) => {
            eprintln!("error: {e}");
            exit(1)
        }
    }
}
