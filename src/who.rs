//! Client host names for the restore log, by reverse DNS through `getent hosts`
//! (a subprocess keeps the binary free of resolver libraries). Cached; a slow
//! or failed lookup just gives no name.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::Mutex,
    time::{Duration, Instant},
};

pub struct HostNames {
    cache: Mutex<HashMap<IpAddr, (Option<String>, Instant)>>,
}

const TTL: Duration = Duration::from_secs(3600);

impl HostNames {
    pub fn new() -> Self {
        Self { cache: Mutex::new(HashMap::new()) }
    }

    pub async fn lookup(&self, ip: IpAddr) -> Option<String> {
        if let Some((name, at)) = self.cache.lock().unwrap().get(&ip)
            && at.elapsed() < TTL
        {
            return name.clone();
        }
        let name = if ip.is_loopback() { Some("localhost".to_owned()) } else { getent(ip).await };
        self.cache.lock().unwrap().insert(ip, (name.clone(), Instant::now()));
        name
    }
}

async fn getent(ip: IpAddr) -> Option<String> {
    let mut cmd = tokio::process::Command::new("getent");
    cmd.args(["hosts", &ip.to_string()]).stdin(std::process::Stdio::null()).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(2), cmd.output()).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    // "192.168.11.53   patrick-desktop.lan patrick-desktop"
    let text = String::from_utf8_lossy(&out.stdout);
    let name = text.split_whitespace().nth(1)?;
    Some(name.to_owned())
}
