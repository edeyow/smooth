//! Notifications that other apps show.
use crate::sqlite::Db;
use crate::Post;
use smooth_core::toast::{face, lines, Face};
use std::collections::HashSet;
use std::ffi::CStr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::OnceLock;
use std::time::Duration;
use windows::core::*;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern, SetWinEventHook, TreeScope_Descendants, UnhookWinEvent, HWINEVENTHOOK, UIA_AutomationIdPropertyId,
    UIA_InvokePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowW, GetClassNameW, GetMessageW, GetWindowTextW, GetWindowThreadProcessId, ShowWindowAsync, ASFW_ANY, CHILDID_SELF, EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED,
    MSG, OBJID_WINDOW, SW_HIDE, WINEVENT_OUTOFCONTEXT,
};
use windows::UI::Notifications::Management::*;
use windows::UI::Notifications::*;

static SUPPRESS: AtomicBool = AtomicBool::new(false);
static NUDGE: OnceLock<std::sync::Mutex<Sender<Cmd>>> = OnceLock::new();

/// Hide Windows' own floating toast banner window (`ShellExperienceHost` `"New notification"`)
/// while Smooth is showing its own notification card, without disabling notification delivery.
pub fn suppress(on: bool) {
    SUPPRESS.store(on, Relaxed);
}

/// Invoke Windows' real (hidden) toast banner via UI Automation so the app receives its
/// genuine activation callback (opening the exact Discord channel, browser tab, or thread).
pub fn activate(title: &str, body: &str) -> bool {
    let mut found = HWND::default();
    for name in [w!("New notification"), w!("Nowe powiadomienie")] {
        if let Ok(h) = unsafe { FindWindowW(w!("Windows.UI.Core.CoreWindow"), name) } {
            if !h.is_invalid() {
                found = h;
                break;
            }
        }
    }
    if found.is_invalid() {
        return false;
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Ok(uia): Result<IUIAutomation> = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) else {
            return false;
        };
        let Ok(root) = uia.ElementFromHandle(found) else {
            return false;
        };
        let Ok(cond) = uia.CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from("NormalToastView")) else {
            return false;
        };
        let Ok(list) = root.FindAll(TreeScope_Descendants, &cond) else {
            return false;
        };
        let count = list.Length().unwrap_or(0);
        if count <= 0 {
            return false;
        }
        let needle_title = title.trim();
        let needle_body = body.lines().next().unwrap_or("").trim();
        let mut pick: Option<IUIAutomationElement> = None;
        for i in 0..count {
            let Ok(el) = list.GetElement(i) else { continue };
            let name = el.CurrentName().map(|s| s.to_string()).unwrap_or_default();
            if (!needle_title.is_empty() && name.contains(needle_title)) || (!needle_body.is_empty() && name.contains(needle_body)) {
                pick = Some(el);
                break;
            }
        }
        if pick.is_none() && count == 1 {
            pick = list.GetElement(0).ok();
        }
        let Some(el) = pick else { return false };
        let Ok(pat): Result<IUIAutomationInvokePattern> = el.GetCurrentPatternAs(UIA_InvokePatternId) else {
            return false;
        };
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        pat.Invoke().is_ok()
    }
}

fn is_toast_banner(h: HWND) -> bool {
    unsafe {
        let mut cls = [0u16; 64];
        let n = GetClassNameW(h, &mut cls) as usize;
        if &cls[..n] != w!("Windows.UI.Core.CoreWindow").as_wide() {
            return false;
        }
        let mut title = [0u16; 64];
        let tn = GetWindowTextW(h, &mut title) as usize;
        let title = String::from_utf16_lossy(&title[..tn]);
        if !matches!(title.as_str(), "New notification" | "Nowe powiadomienie") {
            return false;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        crate::util::process_path(pid).is_some_and(|p| p.to_lowercase().ends_with("\\shellexperiencehost.exe"))
    }
}

unsafe extern "system" fn banner_hook(_: HWINEVENTHOOK, _: u32, h: HWND, obj: i32, child: i32, _: u32, _: u32) {
    if obj != OBJID_WINDOW.0 || child != CHILDID_SELF as i32 || h.is_invalid() {
        return;
    }
    if is_toast_banner(h) {
        if SUPPRESS.load(Relaxed) {
            unsafe {
                let _ = ShowWindowAsync(h, SW_HIDE);
            }
        }
        if let Some(tx) = NUDGE.get().and_then(|m| m.lock().ok()) {
            let _ = tx.send(Cmd::Look);
        }
    }
}

fn watch_banners(tx: Sender<Cmd>) {
    let _ = NUDGE.set(std::sync::Mutex::new(tx));
    crate::util::thread("toast-banner", move || unsafe {
        let h1 = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(banner_hook), 0, 0, WINEVENT_OUTOFCONTEXT);
        let h2 = SetWinEventHook(EVENT_OBJECT_UNCLOAKED, EVENT_OBJECT_UNCLOAKED, None, Some(banner_hook), 0, 0, WINEVENT_OUTOFCONTEXT);
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {}
        if !h1.is_invalid() {
            let _ = UnhookWinEvent(h1);
        }
        if !h2.is_invalid() {
            let _ = UnhookWinEvent(h2);
        }
    });
}

#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub id: u32,
    pub app: String,
    pub aumid: String,
    pub title: String,
    pub body: String,
    /// Seconds since 1970, UTC.
    pub at: i64,
    pub face: Option<Face>,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Windows does not let us read them.
    Denied,
    /// Everything there is, and which of it is new.
    All(Vec<Note>, Vec<u32>),
}
#[derive(Clone, Copy, Debug)]
pub enum Cmd {
    Look,
    Remove(u32),
    Clear,
}

/// Read them from the list that Windows itself keeps. The official way to the words of a notification brings
/// some builds of Windows 11 down, along with whoever asked, as soon as there are three of them. It also leaves
/// out the pictures. `None` when the list cannot be read or looks different than expected. `known` are those
/// from the last time.
fn read(ids: &[u32], known: &[Note]) -> Option<Vec<Note>> {
    const ONE: &CStr = c"SELECT n.Payload, h.PrimaryId, n.ArrivalTime FROM Notification n JOIN NotificationHandler h ON h.RecordId = n.HandlerId WHERE n.Id = ?1 ORDER BY n.ArrivalTime DESC LIMIT 1";
    let dir = std::env::var_os("LOCALAPPDATA")?;
    let db = Db::open(&Path::new(&dir).join(r"Microsoft\Windows\Notifications\wpndatabase.db"))?;
    let mut out = vec![];
    for id in ids {
        let Some([xml, sender, at]) = db.rows(ONE, *id as i64)?.pop().and_then(|r| <[String; 3]>::try_from(r).ok()) else { continue };
        let mut lines = lines(&xml);
        let title = if lines.is_empty() { String::new() } else { lines.remove(0) };
        out.push(Note {
            id: *id,
            app: known.iter().find(|n| n.aumid == sender).map_or_else(|| crate::apps::sender_name(&sender), |n| n.app.clone()),
            aumid: sender,
            title,
            body: lines.join("\n"),
            at: at.parse::<i64>().unwrap_or(0) / 10_000_000 - 11_644_473_600,
            face: face(&xml),
        });
    }
    Some(out)
}
/// The official way, in case the other one stops working.
fn ask(n: &UserNotification) -> Result<Note> {
    // Windows does not say who sent it when the program was not installed as a package.
    let info = n.AppInfo().ok();
    let mut lines = vec![];
    for b in n.Notification()?.Visual()?.Bindings()? {
        for t in b.GetTextElements()? {
            let t = t.Text()?.to_string();
            if !t.trim().is_empty() {
                lines.push(t.trim().to_string());
            }
        }
    }
    let title = if lines.is_empty() { String::new() } else { lines.remove(0) };
    Ok(Note {
        id: n.Id()?,
        app: info.as_ref().and_then(|i| i.DisplayInfo().ok()?.DisplayName().ok()).map(|s| s.to_string()).unwrap_or_default(),
        aumid: info.and_then(|i| i.AppUserModelId().ok()).map(|s| s.to_string()).unwrap_or_default(),
        title,
        body: lines.join("\n"),
        at: n.CreationTime()?.UniversalTime / 10_000_000 - 11_644_473_600,
        face: None,
    })
}

pub fn start(post: Post<Event>) -> Sender<Cmd> {
    let (tx, rx) = channel();
    watch_banners(tx.clone());
    crate::util::thread("notifications", move || {
        let Ok(l) = UserNotificationListener::Current() else { return post(Event::Denied) };
        let allowed = |s: Result<UserNotificationListenerAccessStatus>| s.is_ok_and(|s| s == UserNotificationListenerAccessStatus::Allowed);
        if !allowed(l.GetAccessStatus()) && !allowed(l.RequestAccessAsync().and_then(|a| a.join())) {
            post(Event::Denied);
        }
        let mut last: Vec<Note> = vec![];
        // What there was at the last look, words or not.
        let (mut looked, mut late): (Vec<u32>, u32) = (vec![], 0);
        let mut seen: Option<HashSet<u32>> = None;
        loop {
            // The change event only works for packaged apps, so look every now and then,
            // and retry quickly when a banner just arrived before wpndatabase.db committed.
            let wait = if late > 0 { Duration::from_millis(120) } else { Duration::from_millis(1500) };
            match rx.recv_timeout(wait) {
                Ok(Cmd::Remove(id)) => {
                    let _ = l.RemoveNotification(id);
                }
                Ok(Cmd::Clear) => {
                    let _ = l.ClearNotifications();
                }
                Ok(Cmd::Look) | Err(RecvTimeoutError::Timeout) => {}
                Err(_) => break,
            }
            if !allowed(l.GetAccessStatus()) {
                continue;
            }
            let Ok(list) = l.GetNotificationsAsync(NotificationKinds::Toast).and_then(|a| a.join()) else { continue };
            let ids: Vec<u32> = (&list).into_iter().filter_map(|n| n.Id().ok()).collect();
            if seen.is_some() && ids.len() == looked.len() && ids.iter().all(|i| looked.contains(i)) {
                continue;
            }
            let mut now = match read(&ids, &last) {
                Some(v) => v,
                None if late < 5 => {
                    late += 1;
                    continue;
                }
                None => list.into_iter().filter_map(|n| ask(&n).ok()).collect(),
            };
            // One that is not written down yet is there the next time. If it never is, that is that.
            late = if now.len() < ids.len() && late < 5 { late + 1 } else { 0 };
            looked = if late == 0 { ids } else { vec![] };
            now.retain(|n| !n.title.is_empty() || !n.body.is_empty());
            now.sort_by_key(|n| std::cmp::Reverse(n.at));
            let ids: HashSet<u32> = now.iter().map(|n| n.id).collect();
            // What was there before we started is not news.
            let new = seen.as_ref().map_or(vec![], |s| ids.difference(s).copied().collect());
            seen = Some(ids);
            if now != last {
                last = now.clone();
                post(Event::All(now, new));
            }
        }
    });
    tx
}
