//! Controller-side routing and source fencing for preprovisioned WireGuard
//! transit interfaces. All remote client traffic traverses the central ACL.
use std::{
    collections::BTreeMap,
    net::Ipv4Addr,
    process::Stdio,
    time::{Duration, Instant},
};

use ipnet::Ipv4Net;
use tokio::{io::AsyncWriteExt, process::Command, sync::Mutex};
use vpn_core::{AppError, Result};

const TABLE: &str = "yilian_cluster_transit";
const ROUTE_PROTOCOL: &str = "186";
/// nft 租约元素的最长超时，与控制面租约时长一致。
const MAX_ELEMENT_TTL_MS: i64 = 10_000;
/// 已安装元素剩余寿命低于该值时重写 nft，给网关同步/选举循环留足续期窗口。
const REFRESH_MARGIN_MS: i64 = 5_000;
/// 即使期望状态未变，也定期全量对账一次内核路由与 nft，修复被外部改动的状态。
const FULL_RECONCILE: Duration = Duration::from_secs(30);

pub struct RouteLease {
    pub vpn_ip: String,
    pub public_key: String,
    pub interface: String,
    pub routes: Vec<String>,
    pub issued_until: i64,
}

pub struct TransitLink {
    pub interface: String,
    pub peer_ip: Ipv4Addr,
    pub local_ip: Ipv4Addr,
}

pub struct Transit {
    links: Vec<TransitLink>,
    local_interface: String,
    subnet: Ipv4Net,
    dns: Ipv4Addr,
    /// 上次成功写入内核的状态；同时串行化并发的 apply。
    applied: Mutex<Option<Applied>>,
    #[cfg(test)]
    mock: bool,
    #[cfg(test)]
    installs: std::sync::atomic::AtomicUsize,
}

/// nft 防护中的一个网段：`iface` 为 None 表示仅保留（一律拒绝）。
#[derive(Clone, PartialEq, Eq)]
struct FenceElement {
    net: Ipv4Net,
    iface: Option<String>,
    ttl_ms: i64,
    is_site: bool,
}

/// 已安装的路由与 nft 防护。元素带超时，到期即失效（fail-closed），
/// 因此只有在结构不变、到期时间未被缩短且剩余寿命充足时才能跳过重写。
struct Applied {
    routes: BTreeMap<Ipv4Net, String>,
    elements: Vec<FenceElement>,
    /// 与 `elements` 一一对应的内核到期时间（毫秒时间戳）；保留网段为 None。
    expiries: Vec<Option<i64>>,
    reconciled_at: Instant,
}

impl Applied {
    fn new(routes: BTreeMap<Ipv4Net, String>, elements: Vec<FenceElement>, now: i64) -> Self {
        let expiries = elements
            .iter()
            .map(|element| element.iface.as_ref().map(|_| now + element.ttl_ms))
            .collect();
        Self {
            routes,
            elements,
            expiries,
            reconciled_at: Instant::now(),
        }
    }

    fn covers(
        &self,
        routes: &BTreeMap<Ipv4Net, String>,
        elements: &[FenceElement],
        now: i64,
    ) -> bool {
        let same_shape = |old: &FenceElement, new: &FenceElement| {
            old.net == new.net && old.iface == new.iface && old.is_site == new.is_site
        };
        self.reconciled_at.elapsed() < FULL_RECONCILE
            && &self.routes == routes
            && self.elements.len() == elements.len()
            && self.elements.iter().zip(elements).zip(&self.expiries).all(
                |((old, new), installed)| {
                    same_shape(old, new)
                        && installed.is_none_or(|installed| {
                            // 期望到期时间被缩短（撤销/迁移）时必须立即重写；
                            // 否则已安装的元素只会比期望更早到期，仍然安全。
                            now + new.ttl_ms >= installed && installed > now + REFRESH_MARGIN_MS
                        })
                },
            )
    }
}

impl Transit {
    pub async fn start(
        links: Vec<TransitLink>,
        local_interface: &str,
        subnet: Ipv4Net,
    ) -> Result<Self> {
        for link in &links {
            command("wg", &["show", &link.interface, "public-key"]).await?;
        }
        let dns = subnet
            .hosts()
            .next()
            .ok_or_else(|| AppError::Config("VPN 子网缺少网关地址".into()))?;
        let transit = Self {
            links,
            local_interface: local_interface.to_owned(),
            subnet,
            dns,
            applied: Mutex::new(None),
            #[cfg(test)]
            mock: false,
            #[cfg(test)]
            installs: Default::default(),
        };
        // Fence traffic before manipulating routes left behind after a restart.
        transit.apply(&[], &[]).await?;
        for link in &transit.links {
            command(
                "ip",
                &[
                    "-4",
                    "route",
                    "flush",
                    "dev",
                    &link.interface,
                    "proto",
                    ROUTE_PROTOCOL,
                ],
            )
            .await?;
        }
        Ok(transit)
    }

    #[cfg(test)]
    pub fn mock() -> Self {
        Self {
            links: Vec::new(),
            local_interface: "wg0".into(),
            subnet: "10.8.0.0/24".parse().unwrap(),
            dns: "10.8.0.1".parse().unwrap(),
            applied: Mutex::new(None),
            mock: true,
            installs: Default::default(),
        }
    }

    /// 测试用：实际写入内核（mock 下为渲染）的次数。
    #[cfg(test)]
    pub fn install_count(&self) -> usize {
        self.installs.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn local_interface(&self) -> &str {
        &self.local_interface
    }

    pub async fn apply(&self, leases: &[RouteLease], reserved: &[Ipv4Net]) -> Result<()> {
        let mut applied = self.applied.lock().await;
        let now = chrono::Utc::now().timestamp_millis();
        let routes = self.desired_routes(leases)?;
        let elements = fence_elements(leases, reserved, now)?;
        if applied
            .as_ref()
            .is_some_and(|applied| applied.covers(&routes, &elements, now))
        {
            return Ok(());
        }
        // 写入中途失败时内核状态未知，下次必须全量重写。
        *applied = None;
        self.install(&routes, &elements).await?;
        *applied = Some(Applied::new(routes, elements, now));
        Ok(())
    }

    fn desired_routes(&self, leases: &[RouteLease]) -> Result<BTreeMap<Ipv4Net, String>> {
        let mut desired = BTreeMap::new();
        for lease in leases
            .iter()
            .filter(|lease| lease.interface != self.local_interface)
        {
            for net in lease_networks(lease)? {
                if let Some(previous) = desired.insert(net, lease.interface.clone()) {
                    if previous != lease.interface {
                        return Err(AppError::Conflict(format!("多台网关同时声明路由 {net}")));
                    }
                }
            }
        }
        Ok(desired)
    }

    async fn install(
        &self,
        desired: &BTreeMap<Ipv4Net, String>,
        elements: &[FenceElement],
    ) -> Result<()> {
        #[cfg(test)]
        if self.mock {
            self.render_fence(elements, false);
            self.installs
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Ok(());
        }
        let installed = self.installed_routes().await?;
        self.apply_fence(elements).await?;
        let old_routes: Vec<_> = installed
            .iter()
            .filter(|(net, iface)| desired.get(net) != Some(iface))
            .map(|(net, iface)| (*net, iface.clone()))
            .collect();
        for (net, iface) in old_routes {
            let args = [
                "-4",
                "route",
                "del",
                &net.to_string(),
                "dev",
                &iface,
                "proto",
                ROUTE_PROTOCOL,
            ];
            let output = output("ip", &args).await?;
            if !output.status.success()
                && !String::from_utf8_lossy(&output.stderr).contains("No such process")
            {
                return Err(command_error("ip", &output));
            }
        }
        for (net, iface) in desired {
            if installed.get(net) == Some(iface) {
                continue;
            }
            command(
                "ip",
                &[
                    "-4",
                    "route",
                    "add",
                    &net.to_string(),
                    "dev",
                    iface,
                    "proto",
                    ROUTE_PROTOCOL,
                ],
            )
            .await?;
        }
        Ok(())
    }

    async fn installed_routes(&self) -> Result<BTreeMap<Ipv4Net, String>> {
        #[derive(serde::Deserialize)]
        struct Route {
            dst: String,
            dev: Option<String>,
        }
        let routes = output(
            "ip",
            &["-j", "-4", "route", "show", "proto", ROUTE_PROTOCOL],
        )
        .await?;
        if !routes.status.success() {
            return Err(command_error("ip", &routes));
        }
        let routes: Vec<Route> = serde_json::from_slice(&routes.stdout)
            .map_err(|error| AppError::WireGuard(format!("读取集群路由失败：{error}")))?;
        Ok(routes
            .into_iter()
            .filter_map(|route| {
                let iface = route.dev?;
                if !self.links.iter().any(|link| link.interface == iface) {
                    return None;
                }
                // iproute2 emits host routes without an explicit /32.
                let prefix = route.dst.parse::<Ipv4Net>().ok().or_else(|| {
                    route
                        .dst
                        .parse::<Ipv4Addr>()
                        .ok()
                        .and_then(|addr| Ipv4Net::new(addr, 32).ok())
                })?;
                Some((prefix, iface))
            })
            .collect())
    }

    async fn apply_fence(&self, elements: &[FenceElement]) -> Result<()> {
        let exists = output("nft", &["list", "table", "inet", TABLE]).await?;
        if !exists.status.success()
            && !String::from_utf8_lossy(&exists.stderr).contains("No such file")
        {
            return Err(command_error("nft", &exists));
        }
        let script = self.render_fence(elements, exists.status.success());
        let mut child = Command::new("nft")
            .args(["-f", "-"])
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(io)?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| AppError::WireGuard("nft stdin 不可用".into()))?;
        tokio::time::timeout(Duration::from_secs(3), async move {
            stdin.write_all(script.as_bytes()).await.map_err(io)?;
            drop(stdin);
            let output = child.wait_with_output().await.map_err(io)?;
            if !output.status.success() {
                return Err(command_error("nft", &output));
            }
            Ok(())
        })
        .await
        .map_err(|_| AppError::WireGuard("更新集群 nftables 规则超时".into()))?
    }

    fn render_fence(&self, elements: &[FenceElement], exists: bool) -> String {
        let mut script = String::new();
        if exists {
            script.push_str(&format!("delete table inet {TABLE}\n"));
        }
        script.push_str(&format!("add table inet {TABLE}\n"));
        for chain in ["input", "forward", "output"] {
            script.push_str(&format!("add chain inet {TABLE} {chain} {{ type filter hook {chain} priority -110; policy accept; }}\n"));
        }
        script.push_str(&format!("add chain inet {TABLE} to_edge\n"));
        for link in &self.links {
            let TransitLink {
                interface: iface,
                local_ip,
                peer_ip,
            } = link;
            script.push_str(&format!(
                "add rule inet {TABLE} input iifname \"{iface}\" ip saddr {peer_ip} ip daddr {local_ip} icmp type echo-request accept\n\
                 add rule inet {TABLE} output oifname \"{iface}\" ip saddr {local_ip} ip daddr {peer_ip} icmp type echo-reply accept\n"
            ));
        }
        let interfaces = std::iter::once(&self.local_interface)
            .chain(self.links.iter().map(|link| &link.interface))
            .map(|iface| format!("\"{iface}\""))
            .collect::<Vec<_>>()
            .join(", ");
        for (index, element) in elements.iter().enumerate() {
            let FenceElement {
                net,
                iface,
                ttl_ms: ttl,
                is_site,
            } = element;
            if let Some(iface) = iface {
                let name = format!("lease_{index}");
                let source = if *is_site {
                    format!("ip saddr != {}", self.subnet)
                } else {
                    String::new()
                };
                let destination = if *is_site {
                    format!("ip daddr != {}", self.subnet)
                } else {
                    String::new()
                };
                let input = if iface == &self.local_interface {
                    String::new()
                } else {
                    format!(
                        "ip daddr {} meta l4proto {{ tcp, udp }} th dport 53",
                        self.dns
                    )
                };
                script.push_str(&format!(
                    "add set inet {TABLE} {name} {{ type ipv4_addr; flags interval,timeout; timeout {ttl}ms; }}\n\
                     add element inet {TABLE} {name} {{ {net} timeout {ttl}ms }}\n\
                     add rule inet {TABLE} input iifname \"{iface}\" ip saddr @{name} {source} {input} accept\n\
                     add rule inet {TABLE} forward iifname \"{iface}\" ip saddr @{name} {source} jump to_edge\n\
                     add rule inet {TABLE} output oifname \"{iface}\" ip daddr @{name} {destination} accept\n\
                     add rule inet {TABLE} to_edge oifname \"{iface}\" ip daddr @{name} {destination} accept\n",
                ));
            }
            script.push_str(&format!(
                "add rule inet {TABLE} input iifname {{ {interfaces} }} ip saddr {net} drop\n\
                 add rule inet {TABLE} forward iifname {{ {interfaces} }} ip saddr {net} drop\n\
                 add rule inet {TABLE} output oifname {{ {interfaces} }} ip daddr {net} drop\n\
                 add rule inet {TABLE} to_edge oifname {{ {interfaces} }} ip daddr {net} drop\n",
            ));
        }
        for iface in std::iter::once(&self.local_interface)
            .chain(self.links.iter().map(|link| &link.interface))
        {
            script.push_str(&format!(
                "add rule inet {TABLE} input iifname \"{iface}\" drop\n\
                add rule inet {TABLE} forward iifname \"{iface}\" drop\n\
                add rule inet {TABLE} to_edge oifname \"{iface}\" drop\n\
                add rule inet {TABLE} output oifname \"{iface}\" drop\n"
            ));
        }
        script.push_str(&format!(
            "add rule inet {TABLE} to_edge accept\nadd rule inet {TABLE} forward jump to_edge\n"
        ));
        script
    }
}

/// 计算 nft 防护的网段列表：按前缀从长到短稳定排序，保证同一期望状态
/// 得到相同的序列（用于判断是否需要重写）。
fn fence_elements(
    leases: &[RouteLease],
    reserved: &[Ipv4Net],
    now: i64,
) -> Result<Vec<FenceElement>> {
    let mut elements = Vec::new();
    for lease in leases {
        let ttl_ms = lease
            .issued_until
            .saturating_sub(now)
            .clamp(0, MAX_ELEMENT_TTL_MS);
        if ttl_ms == 0 {
            continue;
        }
        for (index, net) in lease_networks(lease)?.into_iter().enumerate() {
            elements.push(FenceElement {
                net,
                iface: Some(lease.interface.clone()),
                ttl_ms,
                is_site: index > 0,
            });
        }
    }
    let active: std::collections::BTreeSet<_> =
        elements.iter().map(|element| element.net).collect();
    elements.extend(
        reserved
            .iter()
            .filter(|net| !active.contains(net))
            .map(|net| FenceElement {
                net: *net,
                iface: None,
                ttl_ms: 0,
                is_site: true,
            }),
    );
    // Match source and destination ownership globally, including when
    // the more-specific prefix belongs to a different transit interface.
    elements.sort_by_key(|element| std::cmp::Reverse(element.net.prefix_len()));
    Ok(elements)
}

pub async fn clear_controller_fence(local_interface: &str) -> Result<()> {
    if !cfg!(target_os = "linux") {
        return Ok(());
    }
    let exists = output("nft", &["list", "table", "inet", TABLE]).await?;
    if !exists.status.success() {
        return if String::from_utf8_lossy(&exists.stderr).contains("No such file") {
            Ok(())
        } else {
            Err(command_error("nft", &exists))
        };
    }
    // Discard old kernel peer state before removing the cluster's last fence.
    if std::path::Path::new("/sys/class/net")
        .join(local_interface)
        .exists()
    {
        command("ip", &["link", "del", local_interface]).await?;
    }
    command("nft", &["delete", "table", "inet", TABLE]).await
}

fn lease_networks(lease: &RouteLease) -> Result<Vec<Ipv4Net>> {
    std::iter::once(format!("{}/32", lease.vpn_ip))
        .chain(lease.routes.iter().cloned())
        .map(|cidr| {
            cidr.parse::<Ipv4Net>()
                .ok()
                .filter(|net| net.prefix_len() > 0)
                .ok_or_else(|| AppError::Config(format!("集群路由无效：{cidr}")))
        })
        .collect()
}

async fn output(program: &str, args: &[&str]) -> Result<std::process::Output> {
    tokio::time::timeout(
        Duration::from_secs(3),
        Command::new(program)
            .args(args)
            .env("LC_ALL", "C")
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| AppError::WireGuard(format!("{program} 命令超时")))?
    .map_err(io)
}

async fn command(program: &str, args: &[&str]) -> Result<()> {
    let result = output(program, args).await?;
    if result.status.success() {
        Ok(())
    } else {
        Err(command_error(program, &result))
    }
}

fn command_error(program: &str, result: &std::process::Output) -> AppError {
    AppError::WireGuard(format!(
        "{program}: {}",
        String::from_utf8_lossy(&result.stderr).trim()
    ))
}

fn io(error: std::io::Error) -> AppError {
    AppError::WireGuard(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> i64 {
        chrono::Utc::now().timestamp_millis()
    }

    fn lease(vpn_ip: &str, interface: &str, routes: &[&str], issued_until: i64) -> RouteLease {
        RouteLease {
            vpn_ip: vpn_ip.into(),
            public_key: format!("pk-{vpn_ip}"),
            interface: interface.into(),
            routes: routes.iter().map(|route| (*route).to_owned()).collect(),
            issued_until,
        }
    }

    #[tokio::test]
    async fn unchanged_state_skips_rewrite_until_margin() {
        let transit = Transit::mock();
        let reserved: Vec<Ipv4Net> = vec!["192.168.50.0/24".parse().unwrap()];
        let leases = |until| vec![lease("10.8.0.20", "wg-east", &["192.168.1.0/24"], until)];

        transit
            .apply(&leases(now() + 10_000), &reserved)
            .await
            .unwrap();
        assert_eq!(transit.install_count(), 1);
        // 网关每秒同步续期：到期时间只会后移，剩余寿命充足时不重写。
        for _ in 0..5 {
            transit
                .apply(&leases(now() + 10_000), &reserved)
                .await
                .unwrap();
        }
        assert_eq!(transit.install_count(), 1);

        // 已安装元素剩余寿命不足 REFRESH_MARGIN 时必须重写续期。
        transit.applied.lock().await.as_mut().unwrap().expiries[0] = Some(now() + 4_000);
        transit
            .apply(&leases(now() + 10_000), &reserved)
            .await
            .unwrap();
        assert_eq!(transit.install_count(), 2);

        // 超过全量对账间隔时，即使状态未变也重写。
        transit.applied.lock().await.as_mut().unwrap().reconciled_at =
            Instant::now() - FULL_RECONCILE;
        transit
            .apply(&leases(now() + 10_000), &reserved)
            .await
            .unwrap();
        assert_eq!(transit.install_count(), 3);
    }

    #[tokio::test]
    async fn shortened_or_changed_leases_rewrite_immediately() {
        let transit = Transit::mock();
        let base = now() + 10_000;
        let east = lease("10.8.0.20", "wg-east", &["192.168.1.0/24"], base);
        transit.apply(&[east], &[]).await.unwrap();
        assert_eq!(transit.install_count(), 1);

        // 到期时间被缩短（撤销/迁移前的收紧）不能沿用旧的更长超时。
        let shortened = lease("10.8.0.20", "wg-east", &["192.168.1.0/24"], base - 3_000);
        transit.apply(&[shortened], &[]).await.unwrap();
        assert_eq!(transit.install_count(), 2);

        // 路由网段变化、迁移到其他网关、租约撤销都会立即重写。
        let routes = lease("10.8.0.20", "wg-east", &["192.168.2.0/24"], now() + 10_000);
        transit.apply(&[routes], &[]).await.unwrap();
        assert_eq!(transit.install_count(), 3);
        let moved = lease(
            "10.8.0.20",
            "wg-node43",
            &["192.168.2.0/24"],
            now() + 10_000,
        );
        transit.apply(&[moved], &[]).await.unwrap();
        assert_eq!(transit.install_count(), 4);
        transit.apply(&[], &[]).await.unwrap();
        assert_eq!(transit.install_count(), 5);
        // 过期租约（ttl 为 0）从防护中移除也属于结构变化。
        transit
            .apply(&[lease("10.8.0.21", "wg-east", &[], now() + 10_000)], &[])
            .await
            .unwrap();
        assert_eq!(transit.install_count(), 6);
        transit
            .apply(&[lease("10.8.0.21", "wg-east", &[], now() - 1)], &[])
            .await
            .unwrap();
        assert_eq!(transit.install_count(), 7);
    }

    #[tokio::test]
    async fn failed_apply_does_not_cache() {
        let transit = Transit::mock();
        let conflict = [
            lease("10.8.0.20", "wg-east", &["192.168.1.0/24"], now() + 10_000),
            lease(
                "10.8.0.21",
                "wg-node43",
                &["192.168.1.0/24"],
                now() + 10_000,
            ),
        ];
        assert!(transit.apply(&conflict, &[]).await.is_err());
        assert_eq!(transit.install_count(), 0);
        assert!(transit.applied.lock().await.is_none());
    }
}
