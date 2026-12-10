//! UART1 on J8: the serial protocol. Lines and commands come from `dps_core::serial`.

use dps_core::controller::CommandResult;
use dps_core::dronecan::board::HARDWARE_VERSION;
use dps_core::schedule::Periodic;
use dps_core::serial::{self, Command, Effect, ErrReason, LineBuffer, MAX_LINE};
use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::Async;
use esp_hal::uart::{Config, UartRx, UartTx};
use log::{error, warn};
use static_cell::StaticCell;

use crate::shared::{self, EventSubscriber, SERIAL_BAUD};
use crate::watchdog;

/// The transmit half, shared by the receive task (replies) and the transmit task.
pub type Tx = Mutex<NoopRawMutex, UartTx<'static, Async>>;

static TX: StaticCell<Tx> = StaticCell::new();

/// Long enough for `OK,REBOOT` to drain at 9600 baud.
const REBOOT_DELAY: Duration = Duration::from_millis(50);

pub fn config(baud: u32) -> Config {
    Config::default().with_baudrate(baud)
}

async fn write(tx: &Tx, mut bytes: &[u8]) {
    let mut tx = tx.lock().await;
    while !bytes.is_empty() {
        match tx.write_async(bytes).await {
            Ok(n) => bytes = &bytes[n..],
            Err(e) => {
                warn!("UART write failed: {e:?}");
                return;
            }
        }
    }
}

/// Reply lines, collected while the controller is locked and sent after.
struct Reply {
    buf: [u8; 1536],
    len: usize,
}

impl Reply {
    fn new() -> Self {
        Self {
            buf: [0; 1536],
            len: 0,
        }
    }

    fn push(&mut self, line: &[u8]) {
        match self.buf.get_mut(self.len..self.len + line.len()) {
            Some(dst) => {
                dst.copy_from_slice(line);
                self.len += line.len();
            }
            None => warn!("serial reply too long; line dropped"),
        }
    }

    /// Adds a line built by one of the `serial::*_line` functions.
    fn line(&mut self, build: impl FnOnce(&mut [u8]) -> Option<usize>) {
        let mut buf = [0u8; MAX_LINE];
        if let Some(n) = build(&mut buf) {
            self.push(&buf[..n]);
        }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

/// Receives and runs commands; switches the baud rate when `SERIAL_BAUD` changes.
#[embassy_executor::task]
pub async fn rx(mut uart: UartRx<'static, Async>, tx: &'static Tx) {
    let mut lines = LineBuffer::<MAX_LINE>::new();
    let mut buf = [0u8; 64];
    loop {
        match select(uart.read_async(&mut buf), SERIAL_BAUD.wait()).await {
            Either::First(Ok(n)) => {
                for &byte in &buf[..n] {
                    let Some(line) = lines.push(byte) else {
                        continue;
                    };
                    let mut reply = Reply::new();
                    let cmd = match line {
                        Ok(line) => match serial::parse(line) {
                            Ok(cmd) => cmd,
                            Err(rejected) => {
                                reply.line(|b| serial::err_line(b, rejected.cmd, rejected.reason));
                                None
                            }
                        },
                        Err(serial::Overflow) => {
                            reply.line(|b| serial::err_line(b, "?", ErrReason::Unknown));
                            None
                        }
                    };
                    if let Some(cmd) = cmd {
                        run(&cmd, &mut reply).await;
                    }
                    write(tx, reply.as_bytes()).await;
                    if cmd == Some(Command::Reboot) {
                        let _ = tx.lock().await.flush_async().await;
                        shared::reboot(REBOOT_DELAY).await;
                    }
                }
            }
            Either::First(Err(e)) => warn!("UART read failed: {e:?}"),
            Either::Second(baud) => {
                let config = config(baud);
                let mut tx = tx.lock().await;
                // Let any reply at the old rate finish first.
                let _ = tx.flush_async().await;
                if let Err(e) = tx.apply_config(&config) {
                    error!("UART baud change failed: {e:?}");
                }
                if let Err(e) = uart.apply_config(&config) {
                    error!("UART baud change failed: {e:?}");
                }
            }
        }
    }
}

async fn run(cmd: &Command, reply: &mut Reply) {
    let previous = shared::with(|c| *c.params());
    let effect = shared::with(|c| serial::handle(cmd, c.params_mut(), |l| reply.push(l)));
    let name = cmd.name();
    match effect {
        Effect::None => {}
        Effect::ParamChanged(id) => shared::apply_param(id),
        Effect::ParamsReset => shared::apply_all_params(&previous),
        Effect::Info => {
            let circuit = shared::with(|c| c.circuit().number());
            let unique_id = shared::unique_id();
            reply.line(|b| {
                serial::info_line(
                    b,
                    circuit,
                    shared::node_id(),
                    env!("CARGO_PKG_VERSION"),
                    HARDWARE_VERSION,
                    &unique_id,
                )
            });
        }
        Effect::Save => {
            if shared::save().await {
                reply.line(|b| serial::ok_line(b, name, None));
            } else {
                reply.line(|b| serial::err_line(b, name, ErrReason::Flash));
            }
        }
        Effect::Cutoff => {
            let detail = match shared::cutoff() {
                CommandResult::Done => None,
                CommandResult::PendingRegen => Some("PENDING_REGEN"),
            };
            reply.line(|b| serial::ok_line(b, name, detail));
        }
        Effect::Restore => {
            shared::restore().await;
            reply.line(|b| serial::ok_line(b, name, None));
        }
        Effect::Reboot => reply.line(|b| serial::ok_line(b, name, None)),
    }
}

/// The `S` line at `SERIAL_RATE_HZ`, the `B` line at 1 Hz and an `E` line for each event.
#[embassy_executor::task]
pub async fn tx(tx: &'static Tx, mut events: EventSubscriber) {
    let mut status = Periodic::new();
    let mut battery = Periodic::new();
    let mut line = [0u8; MAX_LINE];
    loop {
        watchdog::beat(watchdog::Task::SerialTx);
        let rate = shared::with(|c| c.params().serial_rate_hz);
        let deadline = [status.deadline(rate), battery.deadline(1)]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(u64::MAX);
        let wait = Timer::at(Instant::from_millis(deadline));
        match select(events.next_message_pure(), wait).await {
            Either::First((at_ms, event)) => {
                let circuit = shared::with(|c| c.circuit().number());
                if let Some(n) = serial::event_line(&mut line, circuit, at_ms, &event) {
                    write(tx, &line[..n]).await;
                }
            }
            Either::Second(()) => {
                let now = shared::now_ms();
                if status.poll(now, rate) {
                    let s = shared::with(|c| c.status_line(now));
                    if let Some(n) = serial::status_line(&mut line, &s) {
                        write(tx, &line[..n]).await;
                    }
                }
                if battery.poll(now, 1) {
                    let b = shared::with(|c| c.battery_line());
                    if let Some(n) = serial::battery_line(&mut line, &b) {
                        write(tx, &line[..n]).await;
                    }
                }
            }
        }
    }
}

/// Shares the transmit half between the two tasks. Call once.
pub fn init_tx(uart: UartTx<'static, Async>) -> &'static Tx {
    TX.init(Mutex::new(uart))
}
