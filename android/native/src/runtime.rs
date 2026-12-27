use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    sync::{mpsc, watch},
    time::{Instant, timeout, timeout_at},
};
use wechat_protocol::{
    AccountPersistence, AccountState, AsyncPushConnection, DeviceProfile, NativeClient,
    NativeOptions, protobuf as p,
    transport::{DestinationPolicy, NativeHttpTransport, ProtocolTransport},
};
use zeroize::Zeroizing;

use crate::{
    login,
    media::{self, ImagePlan},
    menu::{self, Menu},
    request::{self, Inbox, Submission},
    safeguards::{Block, Limits, poll_delay, restriction_signal},
};

const PREFLIGHT_BUDGET: Duration = Duration::from_secs(15);
const SUBMIT_BUDGET: Duration = Duration::from_secs(15);
const MEDIA_BUDGET: Duration = Duration::from_secs(20);

pub enum Command {
    Login(Arc<AtomicBool>),
    Restore,
    Menu(String),
    Click {
        generation: u32,
        slot: u32,
        image_expected: bool,
    },
    Image(String),
    Fixture(Vec<u8>),
    Diagnostic,
}

impl Command {
    pub fn needs_screen(&self) -> bool {
        !matches!(self, Self::Fixture(_) | Self::Diagnostic)
    }
}

pub struct Queued {
    pub command: Command,
    pub epoch: Option<u64>,
}

#[derive(Clone, Copy)]
pub enum Data {
    Session,
    Inbox,
    Limits,
    Device,
}

pub trait Android: Send + Sync {
    fn event(&self, name: &str, fields: Value, bytes: Option<&[u8]>);
    fn load(&self, kind: Data) -> Result<Option<Zeroizing<Vec<u8>>>>;
    fn save(&self, kind: Data, bytes: &[u8]) -> Result<()>;
    fn diagnostic(&self) -> (bool, bool);
}

struct Persist(Arc<dyn Android>);

impl AccountPersistence for Persist {
    fn persist(&self, previous: &AccountState, accepted: &AccountState) -> Result<()> {
        ensure!(
            previous.device.device_id == accepted.device.device_id,
            "device_identity_changed"
        );
        save_session(&*self.0, accepted)
    }
}

fn save_session(host: &dyn Android, account: &AccountState) -> Result<()> {
    host.save(Data::Session, &Zeroizing::new(serde_json::to_vec(account)?))
}

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    version: u32,
    owner: String,
    inbox: Inbox,
}

pub async fn run(
    host: Arc<dyn Android>,
    mut commands: mpsc::Receiver<Queued>,
    mut screen: watch::Receiver<u64>,
    closing: Arc<AtomicBool>,
    experimental: bool,
) -> Result<()> {
    let transport = ProtocolTransport::native()?;
    let mut runner = Runner {
        host,
        wall_start: transport.clock.unix_time_ms()?,
        monotonic_start: Instant::now(),
        transport,
        active: None,
        limits: Limits::default(),
        loaded: false,
        storage_failed: false,
        restore_attempted: false,
        experimental,
    };
    let mut epoch = 0;
    while !closing.load(Ordering::Acquire) {
        let latest = *screen.borrow_and_update();
        if latest != epoch {
            runner.suspend().await;
            epoch = latest;
            if experimental && epoch % 2 == 1 && runner.ensure_limits() {
                runner.publish_limits();
                if runner.restricted() {
                    status(&*runner.host, "account_restricted");
                }
            }
        }
        let due = runner.active.as_ref().and_then(Active::due);
        let command = tokio::select! {
            biased;
            change = screen.changed() => {
                if change.is_err() { break; }
                continue;
            }
            _ = async {
                if let Some(due) = due {
                    tokio::time::sleep_until(due).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => None,
            command = commands.recv() => {
                let Some(command) = command else { break; };
                if command.epoch.is_some_and(|value| value != epoch || epoch % 2 == 0) {
                    if matches!(command.command, Command::Login(_)) {
                        status(&*runner.host, "login_cancelled");
                    }
                    continue;
                }
                Some(command.command)
            }
        };
        if let Some(Command::Login(stop)) = command {
            // Preserve the one QR challenge across visibility changes. The login future
            // waits on this watch channel before each network step; other work is cancelled below.
            runner.run_login(stop, screen.clone()).await;
            let latest = *screen.borrow_and_update();
            if latest != epoch {
                epoch = latest;
                if epoch % 2 == 0 {
                    runner.suspend().await;
                } else if experimental && runner.ensure_limits() {
                    runner.publish_limits();
                }
            }
        } else {
            tokio::select! {
                biased;
                change = screen.changed() => {
                    if change.is_err() { break; }
                }
                () = runner.step(command) => {}
            }
        }
    }
    runner.suspend().await;
    Ok(())
}

pub fn status(host: &dyn Android, code: &str) {
    host.event("status", json!({"code": code}), None);
}

struct Runner {
    host: Arc<dyn Android>,
    transport: ProtocolTransport,
    wall_start: u64,
    monotonic_start: Instant,
    active: Option<Active>,
    limits: Limits,
    loaded: bool,
    storage_failed: bool,
    restore_attempted: bool,
    experimental: bool,
}

impl Runner {
    fn now(&self) -> u64 {
        self.wall_start.saturating_add(
            u64::try_from(self.monotonic_start.elapsed().as_millis()).unwrap_or(u64::MAX),
        )
    }

    fn restricted(&self) -> bool {
        self.limits.restricted_ms(self.now()) > 0
    }

    fn ensure_limits(&mut self) -> bool {
        if !self.loaded && !self.storage_failed {
            match self.host.load(Data::Limits).and_then(|bytes| {
                bytes
                    .map(|record| serde_json::from_slice::<Limits>(&record).map_err(Into::into))
                    .transpose()
            }) {
                Ok(limits) => {
                    self.limits = limits.unwrap_or_default();
                    self.loaded = true;
                }
                Err(_) => self.storage_failed = true,
            }
        }
        if self.storage_failed {
            status(&*self.host, "safeguard_storage_error");
        }
        !self.storage_failed
    }

    fn write_limits(&mut self, next: Limits) -> Result<()> {
        let record = Zeroizing::new(serde_json::to_vec(&next)?);
        if let Err(error) = self.host.save(Data::Limits, &record) {
            self.storage_failed = true;
            return Err(error);
        }
        self.limits = next;
        self.publish_limits();
        Ok(())
    }

    fn publish_limits(&self) {
        let now = self.now();
        self.host.event(
            "limits",
            json!({
                "observationMs": self.limits.observation_ms(now),
                "cooldownMs": self.limits.cooldown_ms(now),
                "restrictedMs": self.limits.restricted_ms(now),
                "loginCooldownMs": self.limits.login_cooldown_ms(now),
                "needsRevalidation": self.limits.needs_revalidation(),
            }),
            None,
        );
    }

    fn saved_account(&self) -> Result<Option<AccountState>> {
        self.host
            .load(Data::Session)?
            .map(|bytes| serde_json::from_slice::<AccountState>(&bytes).map_err(Into::into))
            .transpose()
    }

    async fn suspend(&mut self) {
        if let Some(mut active) = self.active.take() {
            active.push = None;
            let _ = active.client.shutdown().await;
        }
    }

    async fn failure(&mut self, error: &anyhow::Error, fallback: &str) {
        if restriction_signal(error) {
            self.hold().await;
        } else if self.storage_failed {
            status(&*self.host, "safeguard_storage_error");
            self.suspend().await;
        } else {
            status(&*self.host, fallback);
        }
    }

    async fn hold(&mut self) {
        // Fence the account before storage or UI callbacks. No automatic auth fallback.
        if let Some(active) = self.active.as_mut() {
            active.push = None;
            let _ = active.client.stop();
        }
        let mut next = self.limits;
        next.refresh_restriction(self.now());
        if self.write_limits(next).is_err() {
            status(&*self.host, "account_restriction_storage_error");
        } else {
            status(&*self.host, "account_restricted");
        }
        self.suspend().await;
    }

    async fn run_login(&mut self, stop: Arc<AtomicBool>, screen: watch::Receiver<u64>) {
        if !self.experimental {
            status(&*self.host, "login_offline_only");
        } else if self.ensure_limits() {
            if self.restricted() {
                self.publish_limits();
                status(&*self.host, "account_restricted");
            } else if let Err(error) = self.login(stop, screen).await {
                let (code, hold) = login::failure_status(&error);
                if hold || restriction_signal(&error) {
                    self.hold().await;
                    status(&*self.host, code);
                } else {
                    self.failure(&error, code).await;
                }
            }
        }
    }

    async fn step(&mut self, command: Option<Command>) {
        match command {
            Some(Command::Fixture(bytes)) => match media::validate_fixture(&bytes) {
                Ok(mime) => self.host.event(
                    "image",
                    json!({"id":"offline-fixture", "mime":mime}),
                    Some(&bytes),
                ),
                Err(_) => status(&*self.host, "image_unavailable"),
            },
            Some(Command::Diagnostic) => {
                let (jni, storage) = self.host.diagnostic();
                self.host
                    .event("diagnostic", json!({"jni":jni, "storage":storage}), None);
            }
            _ if !self.experimental => status(&*self.host, "login_offline_only"),
            _ if !self.ensure_limits() => {}
            _ if self.restricted() => {
                self.publish_limits();
                status(&*self.host, "account_restricted");
            }
            Some(Command::Restore) => self.restore().await,
            Some(Command::Click {
                generation,
                slot,
                image_expected,
            }) => {
                if let Err(error) = self.click(generation, slot, image_expected).await {
                    self.failure(&error, "click_preflight_failed").await;
                }
            }
            operation => {
                let Some(active) = self.active.as_mut() else {
                    status(&*self.host, "session_required");
                    return;
                };
                let (result, fallback) = match operation {
                    Some(Command::Menu(id)) => {
                        if active.reply.is_some() {
                            status(&*active.host, "reply_in_progress");
                            return;
                        }
                        active.menu = None;
                        status(&*active.host, "menu_loading");
                        (active.load_menu(id).await, "menu_unavailable")
                    }
                    Some(Command::Image(id)) => (active.image(&id).await, "image_unavailable"),
                    None => {
                        let result = active.poll_reply().await;
                        if result.is_err() && active.reply.is_some() {
                            let _ = active.finish_reply("reply_unknown");
                        }
                        (result, "reply_unknown")
                    }
                    _ => return,
                };
                if let Err(error) = result {
                    self.failure(&error, fallback).await;
                }
            }
        }
    }

    async fn login(&mut self, stop: Arc<AtomicBool>, screen: watch::Receiver<u64>) -> Result<()> {
        if self.active.is_some() {
            status(&*self.host, "already_active");
            return Ok(());
        }
        let previous = match self.saved_account() {
            Ok(account) => account,
            Err(_) => {
                status(&*self.host, "session_storage_error");
                return Ok(());
            }
        };
        if previous.is_some() && !self.limits.needs_revalidation() {
            status(&*self.host, "restore_existing_session");
            return Ok(());
        }
        let mut next = self.limits;
        if next.reserve_login(self.now()).is_err() {
            self.publish_limits();
            status(&*self.host, "login_cooldown");
            return Ok(());
        }
        let profile = match previous.as_ref() {
            Some(state) => state.device.clone(),
            None => match self.load_or_create_device() {
                Ok(profile) => profile,
                Err(_) => {
                    status(&*self.host, "session_storage_error");
                    return Ok(());
                }
            },
        };
        self.write_limits(next)?;
        let Some(state) =
            login::once(&*self.host, &self.transport, stop, profile, screen.clone()).await?
        else {
            return Ok(());
        };
        if previous.as_ref().is_some_and(|old| {
            old.own_username != state.own_username || old.device.device_id != state.device.device_id
        }) {
            status(&*self.host, "login_identity_mismatch");
            return Ok(());
        }
        let mut next = self.limits;
        if previous.is_none() {
            next.begin_new_account_observation(self.now());
        } else {
            next.start_observation(self.now());
        }
        // Persist the observation hold before storing a newly accepted session.
        self.write_limits(next)?;
        if save_session(&*self.host, &state).is_err() {
            status(&*self.host, "session_storage_error");
            return Ok(());
        }
        if next.needs_revalidation() {
            next.revalidated(self.now());
            self.write_limits(next)?;
        }
        if *screen.borrow() % 2 == 0 {
            status(&*self.host, "session_saved_paused");
            return Ok(());
        }
        status(&*self.host, "session_saved");
        self.activate(state)?;
        Ok(())
    }

    fn load_or_create_device(&self) -> Result<DeviceProfile> {
        if let Some(data) = self.host.load(Data::Device)? {
            let device: DeviceProfile = serde_json::from_slice(&data)?;
            device.validate()?;
            return Ok(device);
        }
        let new = login::profile()?;
        let data = Zeroizing::new(serde_json::to_vec(&new)?);
        self.host.save(Data::Device, &data)?;
        Ok(new)
    }

    async fn restore(&mut self) {
        if self.active.is_some() {
            status(&*self.host, "already_active");
            return;
        }
        let state = match self.saved_account() {
            Ok(Some(state)) => state,
            Ok(None) => {
                status(&*self.host, "idle");
                return;
            }
            Err(_) => {
                status(&*self.host, "session_storage_error");
                return;
            }
        };
        status(&*self.host, "session_restoring");
        let result = self.restore_validated(state).await;
        if let Err(error) = result {
            let fallback = if self.limits.needs_revalidation() {
                "session_revalidation_required"
            } else {
                "session_restore_failed"
            };
            self.failure(&error, fallback).await;
        }
    }

    async fn restore_validated(&mut self, state: AccountState) -> Result<()> {
        let mut next = self.limits;
        // Older builds saved the session without a separate observation record.
        if next.start_observation(self.now()) {
            self.write_limits(next)?;
        }
        let active = Active::new(self.host.clone(), self.transport.clone(), state)?;
        if self.limits.needs_revalidation() {
            if self.restore_attempted {
                status(&*self.host, "session_revalidation_required");
                return Ok(());
            }
            self.restore_attempted = true;
            status(&*self.host, "session_renewing");
            active.client.renew_session(login::NAME).await?;
            next.revalidated(self.now());
            self.write_limits(next)?;
            status(&*self.host, "session_renewed");
        } else {
            // Validate the saved account once without starting a push connection or syncing backlog.
            active.client.heartbeat(&active.inbox.cursor).await?;
        }
        self.install(active);
        Ok(())
    }

    fn activate(&mut self, state: AccountState) -> Result<()> {
        let active = Active::new(self.host.clone(), self.transport.clone(), state)?;
        self.install(active);
        Ok(())
    }

    fn install(&mut self, active: Active) {
        let interrupted = active.interrupted;
        self.active = Some(active);
        self.publish_limits();
        status(&*self.host, "online");
        if interrupted {
            status(&*self.host, "reply_interrupted_unknown");
        }
    }

    async fn click(&mut self, generation: u32, slot: u32, expected: bool) -> Result<()> {
        let mut next = self.limits;
        match next.reserve_click(self.now()) {
            Ok(()) => {}
            Err(block) => {
                self.publish_limits();
                status(
                    &*self.host,
                    match block {
                        Block::Restricted => "account_restricted",
                        Block::Observing => "observation_hold",
                        Block::Cooling => "click_cooldown",
                    },
                );
                return Ok(());
            }
        }
        let Some(active) = self.active.as_mut() else {
            status(&*self.host, "session_required");
            return Ok(());
        };
        let Some(click) = active
            .menu
            .as_ref()
            .and_then(|menu| menu.authorize(generation, slot, expected).ok())
        else {
            status(&*self.host, "menu_unconfirmed");
            return Ok(());
        };
        status(&*self.host, "click_preparing");
        active.preflight().await?;
        let mut next = self.limits;
        if next.reserve_click(self.now()).is_err() {
            if let Some(active) = self.active.as_mut() {
                active.push = None;
            }
            status(&*self.host, "click_cooldown");
            return Ok(());
        }
        // Persist admission before network handoff. A write failure sends nothing.
        self.write_limits(next)?;
        let active = self.active.as_mut().context("account_missing")?;
        let result = active.submit(click).await;
        if result.is_err() {
            active.push = None;
        }
        result
    }
}

struct Active {
    host: Arc<dyn Android>,
    transport: ProtocolTransport,
    client: NativeClient,
    owner: String,
    inbox: Inbox,
    interrupted: bool,
    menu: Option<Menu>,
    generation: u32,
    push: Option<AsyncPushConnection>,
    reply: Option<ReplyTimer>,
}

struct ReplyTimer {
    until: Instant,
    next_poll: Instant,
}

impl Drop for Active {
    fn drop(&mut self) {
        let _ = self.client.stop();
    }
}

impl Active {
    fn new(
        host: Arc<dyn Android>,
        transport: ProtocolTransport,
        state: AccountState,
    ) -> Result<Self> {
        let owner = state.own_username.clone();
        let mut inbox = match host.load(Data::Inbox)? {
            Some(bytes) => {
                let checkpoint: Checkpoint = serde_json::from_slice(&bytes)?;
                ensure!(
                    checkpoint.version == 1 && checkpoint.owner == owner,
                    "checkpoint_invalid"
                );
                checkpoint.inbox
            }
            None => Inbox::default(),
        };
        let interrupted = inbox.is_waiting();
        let has_saved_operation = interrupted || !inbox.candidates.is_empty();
        inbox.reject();
        inbox.candidates.clear();
        let client = NativeClient::from_account_with_transport_and_persistence(
            state,
            NativeOptions::default(),
            transport.clone(),
            Arc::new(Persist(host.clone())),
        )?;
        let mut active = Self {
            host,
            transport,
            client,
            owner,
            inbox,
            interrupted,
            menu: None,
            generation: 0,
            push: None,
            reply: None,
        };
        if has_saved_operation {
            active.commit(active.inbox.clone())?;
        }
        Ok(active)
    }

    fn due(&self) -> Option<Instant> {
        self.reply
            .as_ref()
            .map(|timer| timer.next_poll.min(timer.until))
    }

    fn commit(&mut self, inbox: Inbox) -> Result<()> {
        let checkpoint = Checkpoint {
            version: 1,
            owner: self.owner.clone(),
            inbox,
        };
        self.host.save(
            Data::Inbox,
            &Zeroizing::new(serde_json::to_vec(&checkpoint)?),
        )?;
        self.inbox = checkpoint.inbox;
        Ok(())
    }

    fn publish_candidates(&self) {
        let ids: Vec<_> = self
            .inbox
            .candidates
            .iter()
            .map(|item| item.id.as_str())
            .collect();
        self.host.event("candidates", json!({"ids":ids}), None);
    }

    async fn preflight(&mut self) -> Result<()> {
        ensure!(self.reply.is_none(), "request_pending");
        let (push, batch) = timeout(PREFLIGHT_BUDGET, async {
            let mut push = self.client.open_push_connection().await?;
            push.heartbeat(&self.inbox.cursor).await?;
            let batch = push.sync(&self.inbox.cursor, 6).await?;
            Ok::<_, anyhow::Error>((push, batch))
        })
        .await??;
        let mut next = self.inbox.clone();
        next.apply(batch, &self.owner, self.transport.clock.unix_time_secs()?);
        self.commit(next)?;
        self.push = Some(push);
        Ok(())
    }

    async fn load_menu(&mut self, id: String) -> Result<()> {
        menu::validate_id(&id)?;
        let contact = self
            .client
            .lookup_contacts(std::slice::from_ref(&id))
            .await?;
        let record = contact
            .contacts
            .iter()
            .find(|entry| entry.username == id)
            .context("account_not_found")?;
        let fields = p::decode(&record.raw)?;
        // Same mask/value fields as wechat-core/contact_record.rs and protocol/contact_marks.rs.
        ensure!(
            p::scalar(&fields, 7)? & 1 != 0 && p::scalar(&fields, 8)? & 1 != 0,
            "account_not_followed"
        );
        let reply = self
            .client
            .sync_official_account_attributes(&id, &[])
            .await?;
        let ext = reply
            .get("ExternalInfo")
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
        let menu = reply
            .get("MMBizMenu")
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| ext.as_ref()?.get("MMBizMenu").map(Value::to_string))
            .context("menu_missing")?;
        self.generation = self
            .generation
            .checked_add(1)
            .context("menu_generation_exhausted")?;
        let menu = Menu::parse(id, self.generation, &menu)?;
        let mut result = serde_json::to_value(&menu)?;
        result["displayName"] = json!(record.nickname.as_deref().unwrap_or(""));
        self.host.event("menu", result, None);
        self.menu = Some(menu);
        Ok(())
    }

    async fn submit(&mut self, click: menu::Click) -> Result<()> {
        let mut next = self.inbox.clone();
        let wall = self.transport.clock.unix_time_secs()?;
        let until = Instant::now() + Duration::from_secs(u64::from(request::WINDOW));
        next.arm(click.account.clone(), wall)?;
        self.commit(next)?;
        self.publish_candidates();
        status(&*self.host, "click_sending");
        match request::submit_once(
            self.client
                .click_official_account_menu(&click.account, click.id, &click.key),
            SUBMIT_BUDGET,
        )
        .await
        {
            Submission::Accepted => status(&*self.host, "click_accepted"),
            Submission::Unknown => status(&*self.host, "click_unknown"),
            Submission::Rejected => {
                self.finish_reply("click_rejected")?;
                return Ok(());
            }
            Submission::SessionRejected(error) => return Err(error.into()),
        }
        self.reply = Some(ReplyTimer {
            until,
            next_poll: Instant::now() + poll_delay(8_000),
        });
        Ok(())
    }

    fn finish_reply(&mut self, code: &str) -> Result<()> {
        self.push = None;
        self.reply = None;
        let mut next = self.inbox.clone();
        next.reject();
        let result = self.commit(next);
        status(&*self.host, code);
        result
    }

    async fn poll_reply(&mut self) -> Result<()> {
        let Some(timer) = self.reply.as_mut() else {
            return Ok(());
        };
        let until = timer.until;
        if Instant::now() >= until {
            return self.finish_window();
        }
        let push = self.push.as_mut().context("push_missing")?;
        let batch = match timeout_at(until, push.sync(&self.inbox.cursor, 6)).await {
            Ok(Ok(batch)) => batch,
            Err(_) => return self.finish_window(),
            Ok(Err(error)) => {
                let finish = self.finish_reply("reply_unknown");
                if restriction_signal(&error) {
                    return Err(error);
                }
                return finish;
            }
        };
        let mut next = self.inbox.clone();
        let previous = next.candidates.len();
        let non_image = next.apply(batch, &self.owner, self.transport.clock.unix_time_secs()?);
        if let Err(error) = self.commit(next) {
            self.push = None;
            self.reply = None;
            return Err(error);
        }
        if non_image {
            self.menu = None;
            self.publish_candidates();
            return self.finish_reply("reply_not_image");
        }
        if self.inbox.candidates.len() > previous {
            self.publish_candidates();
        }
        if let Some(timer) = self.reply.as_mut() {
            timer.next_poll = Instant::now() + poll_delay(8_000);
        }
        Ok(())
    }

    fn finish_window(&mut self) -> Result<()> {
        self.finish_reply(if self.inbox.candidates.is_empty() {
            "reply_unknown"
        } else {
            "reply_window_complete"
        })
    }

    async fn image(&mut self, id: &str) -> Result<()> {
        let candidate = self
            .inbox
            .candidates
            .iter()
            .find(|candidate| candidate.id == id)
            .context("image_unavailable")?;
        status(&*self.host, "image_downloading");
        let image_deadline = Instant::now() + MEDIA_BUDGET;
        // A user-requested download must not postpone the reply window past its deadline.
        let until = self
            .reply
            .as_ref()
            .map_or(image_deadline, |timer| timer.until.min(image_deadline));
        let (mime, bytes) = timeout_at(until, self.get_image(&candidate.metadata)).await??;
        self.host
            .event("image", json!({"id":id, "mime":mime}), Some(&bytes));
        Ok(())
    }

    async fn get_image(&self, metadata: &str) -> Result<(String, Vec<u8>)> {
        let plans = media::discover(metadata)?;
        let http = NativeHttpTransport::new(DestinationPolicy::PublicOnly)?;
        let mut cdn = None;
        if plans.iter().any(|plan| matches!(plan, ImagePlan::Cdn(_))) {
            match self.client.cdn_config().await {
                Ok(config) => {
                    cdn =
                        wechat_protocol::media::CdnClient::new(config, Duration::from_secs(12)).ok()
                }
                Err(error) if restriction_signal(&error) => return Err(error),
                Err(_) => {}
            }
        }
        for (index, plan) in plans.iter().enumerate() {
            if index != 0 {
                tokio::time::sleep(poll_delay(2_000)).await;
            }
            match media::download(plan, cdn.as_ref(), &http, &*self.transport.clock).await {
                Ok(image) => return Ok(image),
                Err(error) if restriction_signal(&error) => return Err(error),
                Err(_) => {}
            }
        }
        anyhow::bail!("image_unavailable")
    }
}
