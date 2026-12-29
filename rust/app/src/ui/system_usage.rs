//! A small, view-owned sampler. No process enumeration, shell commands or global
//! workspace state changes. The task is canceled when the view is dropped.
use gpui_kit::*;
use std::{sync::OnceLock, time::Duration};

#[derive(Default, Clone, Copy, PartialEq, Debug)]
struct Reading {
    cpu: Option<u8>,
    ram: Option<u8>,
}

fn pct(used: u64, total: u64) -> Option<u8> {
    if total == 0 {
        return None;
    }
    Some(((used.min(total) * 100 + total / 2) / total) as u8)
}

fn busy(prev: [u32; 4], now: [u32; 4]) -> Option<u8> {
    let delta: [u64; 4] = std::array::from_fn(|i| now[i].wrapping_sub(prev[i]) as u64);
    let total = delta.iter().sum::<u64>();
    pct(total - delta[libc::CPU_STATE_IDLE as usize], total)
}

#[derive(Default)]
struct Sampler {
    ticks: Option<[u32; 4]>,
}

impl Sampler {
    fn read(&mut self) -> Reading {
        // Reuse a single Mach send right for this process. Calling mach_host_self
        // on every sample would accumulate references to the same port.
        static HOST: OnceLock<libc::mach_port_t> = OnceLock::new();
        #[allow(deprecated)]
        let host = *HOST.get_or_init(|| unsafe { libc::mach_host_self() });
        static TOTAL_PAGES: OnceLock<u64> = OnceLock::new();
        let total = *TOTAL_PAGES.get_or_init(|| unsafe {
            let mut bytes = 0u64;
            let mut len = size_of::<u64>();
            let size = libc::sysconf(libc::_SC_PAGESIZE);
            if size <= 0
                || libc::sysctlbyname(
                    c"hw.memsize".as_ptr(),
                    (&mut bytes as *mut u64).cast(),
                    &mut len,
                    std::ptr::null_mut(),
                    0,
                ) != 0
            {
                return 0;
            }
            bytes / size as u64
        });
        let mut reading = Reading::default();
        // The Mach ABI counts 32-bit integer slots. Use libc's matching C layouts and counts.
        unsafe {
            let mut info: libc::host_cpu_load_info = std::mem::zeroed();
            let mut n = libc::HOST_CPU_LOAD_INFO_COUNT;
            if libc::host_statistics(
                host,
                libc::HOST_CPU_LOAD_INFO,
                (&raw mut info).cast(),
                &mut n,
            ) == 0
                && n == libc::HOST_CPU_LOAD_INFO_COUNT
            {
                reading.cpu = self
                    .ticks
                    .replace(info.cpu_ticks)
                    .and_then(|last| busy(last, info.cpu_ticks));
            }
            let mut vm: libc::vm_statistics64 = std::mem::zeroed();
            let mut n = libc::HOST_VM_INFO64_COUNT;
            if libc::host_statistics64(host, libc::HOST_VM_INFO64, (&raw mut vm).cast(), &mut n)
                == 0
                && n == libc::HOST_VM_INFO64_COUNT
            {
                // Resident private pages, wired memory and physical compressor storage.
                // Exclude purgeable pages and the filesystem cache.
                let used = vm.internal_page_count.saturating_sub(vm.purgeable_count) as u64
                    + vm.wire_count as u64
                    + vm.compressor_page_count as u64;
                reading.ram = pct(used, total);
            }
        }
        reading
    }
}

struct Meter {
    value: Reading,
    _task: Task<()>,
}

pub(super) fn element(id: &str, window: &mut Window, cx: &mut App) -> AnyElement {
    window
        .use_keyed_state(
            SharedString::from(format!("system-usage:{id}")),
            cx,
            |_, cx| {
                let mut sampler = Sampler::default();
                let value = sampler.read();
                let task = cx.spawn(async move |this, cx| loop {
                    cx.background_executor().timer(Duration::from_secs(3)).await;
                    let (next, value) = cx
                        .background_spawn(async move {
                            let value = sampler.read();
                            (sampler, value)
                        })
                        .await;
                    sampler = next;
                    if this
                        .update(cx, |meter: &mut Meter, cx| {
                            if meter.value != value {
                                meter.value = value;
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                });
                Meter { value, _task: task }
            },
        )
        .into_any_element()
}

impl Render for Meter {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let metric = |name: &'static str, value: Option<u8>| {
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .child(div().opacity(0.65).child(name))
                .child(
                    div()
                        .w(px(32.))
                        .child(value.map_or_else(|| "–".to_string(), |v| format!("{v}%"))),
                )
        };
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .child(metric("CPU", self.value.cpu))
            .child(metric("RAM", self.value.ram))
    }
}

#[cfg(test)]
mod tests {
    use super::{busy, pct, Sampler};
    #[test]
    fn uses_intervals_and_handles_wrap() {
        assert_eq!(busy([0; 4], [0; 4]), None);
        assert_eq!(busy([100, 20, 15, 2], [111, 25, 95, 6]), Some(20));
        assert_eq!(busy([u32::MAX, 0, 0, 0], [0, 0, 3, 0]), Some(25));
        assert_eq!(pct(230, 200), Some(100));
        assert_eq!(pct(4, 0), None);
    }
    #[test]
    fn mac_counters_are_available() {
        let mut s = Sampler::default();
        let first = s.read();
        assert!(first.ram.is_some() && first.cpu.is_none());
        std::thread::sleep(std::time::Duration::from_secs(3));
        let second = s.read();
        assert!(second.cpu.is_some());
        let t = std::time::Instant::now();
        for _ in 0..1000 {
            std::hint::black_box(s.read());
        }
        eprintln!(
            "sample: {second:?}, cost per pair of reads: {:?}",
            t.elapsed() / 1000
        );
    }
}
