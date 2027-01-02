//! Runs a small web server for a long time with each allocator, and reports its
//! response times, processor time and memory.
//!
//! cargo run --release --manifest-path compare/Cargo.toml --bin server -- [seconds] [allocator]
//!
//! The server is a child process that keeps items in memory, like a cache. It uses one
//! thread per connection, and drops the oldest items when it is full. The load comes
//! from this process at a fixed rate. Item sizes change during the run, which leaves
//! behind the gaps that make the memory of long-running servers grow. Every item that
//! comes back is checked.

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// The second one is `FastAlloc` with its background cleaner.
const NAMES: [&str; 5] = ["FastAlloc", "+ cleaner", "mimalloc", "jemalloc", "system"];
const SYSTEM: u8 = 4;
const VARIABLE: &std::ffi::CStr = c"SERVER_ALLOCATOR";

/// The allocator named by `SERVER_ALLOCATOR`, read before the first allocation.
struct Chosen;
static CHOICE: AtomicU8 = AtomicU8::new(u8::MAX);

#[cold]
fn choose() -> u8 {
    // SAFETY: nothing changes the environment, and a found value is a valid C string.
    let choice = unsafe {
        let value = libc::getenv(VARIABLE.as_ptr());
        // Not set in the process that makes the load, which uses the system allocator.
        if value.is_null() { SYSTEM } else { (*value as u8).wrapping_sub(b'0').min(SYSTEM) }
    };
    CHOICE.store(choice, Relaxed);
    choice
}

macro_rules! forward {
    ($method:ident($($arg:expr),*)) => {
        match CHOICE.load(Relaxed) {
            0 | 1 => heapstash::FastAlloc.$method($($arg),*),
            2 => mimalloc::MiMalloc.$method($($arg),*),
            3 => tikv_jemallocator::Jemalloc.$method($($arg),*),
            SYSTEM => System.$method($($arg),*),
            _ => {
                choose();
                Chosen.$method($($arg),*)
            }
        }
    };
}

// SAFETY: every call goes to the same allocator, because the choice never changes.
unsafe impl GlobalAlloc for Chosen {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { forward!(alloc(layout)) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        unsafe { forward!(alloc_zeroed(layout)) }
    }
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        unsafe { forward!(dealloc(p, layout)) }
    }
    unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        unsafe { forward!(realloc(p, layout, size)) }
    }
}

#[global_allocator]
static GLOBAL: Chosen = Chosen;

// The server.

const SHARDS: usize = 64;
const CAPACITY: usize = 128 << 20;

#[derive(Clone)]
struct Item {
    name: String,
    tags: Vec<String>,
    data: Vec<u8>,
}

impl Item {
    fn size(&self) -> usize {
        let tags = self.tags.iter().map(|tag| tag.len() + size_of::<String>());
        size_of::<Self>() + self.name.len() + self.data.len() + tags.sum::<usize>()
    }
}

#[derive(Default)]
struct Shard {
    items: HashMap<u64, Arc<Item>>,
    oldest: VecDeque<u64>,
    size: usize,
}

impl Shard {
    fn insert(&mut self, id: u64, item: Item) {
        self.size += item.size();
        match self.items.insert(id, Arc::new(item)) {
            Some(old) => self.size -= old.size(),
            None => self.oldest.push_back(id),
        }
        while self.size > CAPACITY / SHARDS {
            let id = self.oldest.pop_front().unwrap();
            self.size -= self.items.remove(&id).unwrap().size();
        }
    }
}

type Store = [Mutex<Shard>; SHARDS];

fn respond(store: &Store, path: &str, body: Vec<u8>) -> Option<Vec<u8>> {
    let (kind, rest) = path.strip_prefix('/')?.split_once('/')?;
    let id: u64 = rest.parse().ok()?;
    let shard = &store[id as usize % SHARDS];
    match kind {
        "put" => {
            let split = body.iter().position(|&b| b == b'\n')?;
            let mut words = str::from_utf8(&body[..split]).ok()?.split(',').map(String::from);
            let name = words.next()?;
            let item = Item { name, tags: words.collect(), data: body[split + 1..].to_vec() };
            shard.lock().unwrap().insert(id, item);
            Some(b"stored".to_vec())
        }
        "get" => {
            let item = shard.lock().unwrap().items.get(&id).cloned();
            Some(item.map(|item| item.data.clone()).unwrap_or_default())
        }
        // Lists 50 items as JSON, sorted by name.
        "list" => {
            let mut found: Vec<(String, Vec<String>, usize)> = {
                let shard = shard.lock().unwrap();
                let some = shard.items.values().take(50);
                some.map(|i| (i.name.clone(), i.tags.clone(), i.data.len())).collect()
            };
            found.sort();
            let mut json = String::from("[");
            for (name, tags, size) in found {
                write!(json, r#"{{"name":"{name}","tags":{tags:?},"size":{size}}},"#).unwrap();
            }
            json.push(']');
            Some(json.into_bytes())
        }
        _ => None,
    }
}

/// Reads the headers and the body of a request or a response.
fn read_message(stream: &mut impl BufRead) -> Option<(String, Vec<u8>)> {
    let mut first = String::new();
    if stream.read_line(&mut first).ok()? == 0 {
        return None; // The other side closed the connection.
    }
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        stream.read_line(&mut line).ok()?;
        let Some((key, value)) = line.trim_end().split_once(": ") else { break };
        headers.insert(key.to_lowercase(), value.to_string());
    }
    let mut body = vec![0; headers.get("content-length")?.parse().ok()?];
    stream.read_exact(&mut body).ok()?;
    Some((first, body))
}

fn serve() {
    if CHOICE.load(Relaxed) == 1 {
        heapstash::FastAlloc.clean_in_background().unwrap();
    }
    let store: Arc<Store> = Arc::new(std::array::from_fn(|_| Default::default()));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    println!("{}", listener.local_addr().unwrap().port());
    for stream in listener.incoming() {
        let (mut stream, store) = (stream.unwrap(), store.clone());
        stream.set_nodelay(true).unwrap();
        thread::spawn(move || {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            while let Some((first, body)) = read_message(&mut reader) {
                let path = first.split(' ').nth(1).unwrap_or_default();
                let (status, body) = match respond(&store, path, body) {
                    Some(body) => ("200 OK", body),
                    None => ("400 Bad Request", Vec::new()),
                };
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n", body.len());
                let mut reply = head.into_bytes();
                reply.extend_from_slice(&body);
                if stream.write_all(&reply).is_err() {
                    break;
                }
            }
        });
    }
}

// The load.

const CONNECTIONS: u64 = 32;
const PER_SECOND: u64 = 16_000;
/// A connection is replaced after this many requests, and with it the server's thread.
const PER_CONNECTION: usize = 5_000;
const IDS: u64 = 200_000;
/// Smallest and largest items, changing every tenth of the run.
const SIZES: [(u64, u64); 5] = [(16, 65536), (2048, 6144), (200, 1000), (8192, 32768), (16, 4096)];

struct Random(u64);
impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
    /// Every doubling in size is about equally likely.
    fn size(&mut self, (low, high): (u64, u64)) -> usize {
        let limit = (low << self.below(u64::from((high / low).ilog2()) + 1)).min(high / 2);
        (limit + self.below(limit)) as usize
    }
}

/// Response times in buckets about 3% wide.
struct Times(Vec<u64>);
impl Times {
    fn add(&mut self, time: Duration) {
        let n = (time.as_nanos() as u64).max(64);
        let power = n.ilog2();
        self.0[(power as usize) * 32 + (n >> (power - 5)) as usize - 32] += 1;
    }
    /// The time in microseconds that this share of the requests stayed under.
    fn at(&self, share: f64) -> f64 {
        let mut left = (self.0.iter().sum::<u64>() as f64 * share) as u64;
        for (i, &count) in self.0.iter().enumerate() {
            if count > left {
                return ((i % 32 + 33) as f64) * 2f64.powi(i as i32 / 32 - 5) / 1000.0;
            }
            left -= count;
        }
        f64::NAN
    }
}

fn send(port: u16, number: u64, start: Instant, length: Duration) -> Times {
    let mut random = Random((number + 1) * 0x9E37_79B9);
    let mut times = Times(vec![0; 64 * 32]);
    let gap = Duration::from_nanos(1_000_000_000 * CONNECTIONS / PER_SECOND);
    let mut due = start + gap * number as u32 / CONNECTIONS as u32;
    loop {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_nodelay(true).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        for _ in 0..PER_CONNECTION {
            due += gap;
            let passed = due - start;
            if passed >= length {
                return times;
            }
            let id = random.below(IDS);
            let letter = b'a' + (id % 26) as u8;
            let (kind, body) = match random.below(100) {
                0..40 => {
                    let phase = (passed.as_nanos() * 10 / length.as_nanos()) as usize;
                    let mut body = format!("item number {id}").into_bytes();
                    for _ in 0..random.below(6) {
                        write!(body, ",tag-{}", random.below(1 << 40)).unwrap();
                    }
                    body.push(b'\n');
                    body.resize(body.len() + random.size(SIZES[phase % SIZES.len()]), letter);
                    ("put", body)
                }
                40..95 => ("get", Vec::new()),
                _ => ("list", Vec::new()),
            };
            let mut request = format!(
                "POST /{kind}/{id} HTTP/1.1\r\nHost: localhost\r\nUser-Agent: load\r\n\
                 Accept: */*\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .into_bytes();
            request.extend_from_slice(&body);
            // When the last reply was late, the wait counts too. Sleeping too long does not.
            let now = Instant::now();
            let begin = if now < due {
                thread::sleep(due - now);
                Instant::now()
            } else {
                due
            };
            stream.write_all(&request).unwrap();
            let (first, reply) = read_message(&mut reader).expect("the server stopped");
            times.add(begin.elapsed());
            assert!(first.contains("200"), "the server refused a request");
            if kind == "get" {
                assert!(reply.iter().all(|&b| b == letter), "an item was damaged");
            }
        }
    }
}

/// Memory the process uses now, in MiB.
fn memory(process: &Child) -> f64 {
    let mib = f64::from(1 << 20);
    #[cfg(target_vendor = "apple")]
    unsafe {
        // The number Activity Monitor shows. It leaves out freed pages.
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        let id = process.id() as i32;
        let result = libc::proc_pid_rusage(id, libc::RUSAGE_INFO_V4, (&raw mut info).cast());
        assert_eq!(result, 0);
        info.ri_phys_footprint as f64 / mib
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        let status = std::fs::read_to_string(format!("/proc/{}/status", process.id())).unwrap();
        let line = status.lines().find(|line| line.starts_with("VmRSS:")).unwrap();
        line.split_whitespace().nth(1).unwrap().parse::<f64>().unwrap() * 1024.0 / mib
    }
}

/// Processor time in seconds of all children that have finished.
fn child_time() -> f64 {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut usage) };
    let seconds = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    seconds(usage.ru_utime) + seconds(usage.ru_stime)
}

fn measure(which: usize, length: Duration) {
    let time_before = child_time();
    let mut server = Command::new(std::env::current_exe().unwrap())
        .env(VARIABLE.to_str().unwrap(), which.to_string())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut port = String::new();
    BufReader::new(server.stdout.take().unwrap()).read_line(&mut port).unwrap();
    let port = port.trim().parse().unwrap();

    let (start, done, peak) = (Instant::now(), AtomicBool::new(false), AtomicU64::new(0));
    let mut samples = Vec::new();
    let mut times = Times(vec![0; 64 * 32]);
    thread::scope(|scope| {
        let load: Vec<_> = (0..CONNECTIONS)
            .map(|number| scope.spawn(move || send(port, number, start, length)))
            .collect();
        scope.spawn(|| {
            while !done.load(Relaxed) {
                peak.fetch_max(memory(&server) as u64, Relaxed);
                thread::sleep(Duration::from_millis(100));
            }
        });
        // Just before each change of sizes.
        for tenth in 1..=10 {
            let at = start + length * tenth / 10 - Duration::from_millis(200);
            thread::sleep(at.saturating_duration_since(Instant::now()));
            samples.push(memory(&server));
        }
        for thread in load {
            let counts = thread.join().unwrap().0;
            times.0.iter_mut().zip(counts).for_each(|(sum, count)| *sum += count);
        }
        done.store(true, Relaxed);
    });
    thread::sleep(Duration::from_secs(5));
    let idle = memory(&server);
    server.kill().unwrap();
    server.wait().unwrap();

    let requests = times.0.iter().sum::<u64>() as f64;
    print!("{:<10}", NAMES[which]);
    print!("{:>9.1}", (child_time() - time_before) * 1e6 / requests);
    [0.5, 0.99, 0.999, 0.9999].iter().for_each(|&share| print!("{:>9.0}", times.at(share)));
    print!("{:>9}{idle:>9.0}   ", peak.into_inner());
    samples.iter().for_each(|sample| print!("{sample:>5.0}"));
    println!("   ({requests} requests)");
}

fn main() {
    if std::env::var_os(VARIABLE.to_str().unwrap()).is_some() {
        return serve();
    }
    let mut args = std::env::args().skip(1);
    let seconds = args.next().map_or(60, |arg| arg.parse().expect("seconds must be a number"));
    let only = args.next().unwrap_or_default();
    println!("Times in microseconds, memory in MiB. The server holds up to 128 MiB of items.");
    print!("{:<10}", "");
    ["cpu/req", "p50", "p99", "p99.9", "p99.99", "peak", "idle"]
        .iter()
        .for_each(|title| print!("{title:>9}"));
    println!("   memory at each tenth of the run");
    for which in (0..NAMES.len()).filter(|&i| NAMES[i].contains(&only)) {
        measure(which, Duration::from_secs(seconds));
    }
}
