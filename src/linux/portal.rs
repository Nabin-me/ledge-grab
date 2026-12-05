//! Screenshot portal. A method reply opens a request; only Response completes it.
use super::capture_lifecycle::{Bind, Request, portal_token};
use gtk4::gio;
use gio::glib::{self, variant::{ObjectPath, ToVariant}};
use std::{cell::RefCell, collections::HashMap, rc::Rc, time::Duration};

const SERVICE: &str = "org.freedesktop.portal.Desktop";
const DESKTOP: &str = "/org/freedesktop/portal/desktop";
const SCREENSHOT: &str = "org.freedesktop.portal.Screenshot";
const REQUEST: &str = "org.freedesktop.portal.Request";
const DEADLINE: Duration = Duration::from_secs(45);

type Done = Box<dyn FnOnce(Result<String, String>)>;

pub fn capture(conn: &gio::DBusConnection, done: Done) {
    start(conn, SERVICE, DEADLINE, done)
}

struct Pending {
    request: Request<glib::Variant>,
    signal: Option<gio::SignalSubscriptionId>,
    timer: Option<glib::SourceId>,
    done: Option<Done>,
}

struct Capture {
    conn: gio::DBusConnection,
    service: String,
    pending: RefCell<Pending>,
}

impl Capture {
    fn finish(&self, result: Result<String, String>, close: bool) {
        let (signal, timer, done, path) = {
            let mut p = self.pending.borrow_mut();
            if !p.request.finish() {
                return;
            }
            (p.signal.take(), p.timer.take(), p.done.take(), close.then(|| p.request.handle().to_owned()))
        };
        if let Some(signal) = signal {
            self.conn.signal_unsubscribe(signal);
        }
        if let Some(timer) = timer {
            timer.remove();
        }
        if let Some(path) = path {
            self.close(&path);
        }
        if let Some(done) = done {
            done(result);
        }
    }

    fn close(&self, path: &str) {
        self.conn.call(
            Some(&self.service), path, REQUEST, "Close", None, None,
            gio::DBusCallFlags::NO_AUTO_START, 2_000, gio::Cancellable::NONE, |_| {},
        );
    }

    fn deliver(&self, reply: glib::Variant) {
        self.finish(decode_response(&reply), false);
    }
}

fn decode_response(reply: &glib::Variant) -> Result<String, String> {
    match reply.get::<(u32, HashMap<String, glib::Variant>)>() {
        Some((0, fields)) => fields.get("uri").and_then(|v| v.get::<String>())
            .ok_or_else(|| "portal gave no file".to_owned()),
        Some((1, _)) => Err("Screenshot was declined".into()),
        _ => Err("Screenshot portal failed".into()),
    }
}

fn start(conn: &gio::DBusConnection, service: &str, deadline: Duration, done: Done) {
    let Some(sender) = conn.unique_name() else {
        return done(Err("Screenshot portal requires a session bus name".into()));
    };
    let sender = sender.trim_start_matches(':').replace('.', "_");
    let token = match portal_token() {
        Ok(token) => token,
        Err(e) => return done(Err(format!("Could not allocate screenshot portal request: {e}"))),
    };
    let attempt = Rc::new(Capture {
        conn: conn.clone(),
        service: service.to_owned(),
        pending: RefCell::new(Pending {
            request: Request::new(sender, &token),
            signal: None,
            timer: None,
            done: Some(done),
        }),
    });

    // Subscribe before calling, including compatible portals that return a
    // different handle. The state machine correlates only the returned path.
    let response = Rc::clone(&attempt);
    let signal = conn.signal_subscribe(
        Some(service), Some(REQUEST), Some("Response"), None, None, gio::DBusSignalFlags::NONE,
        move |_, _, path, _, _, parameters| {
            let reply = response.pending.borrow_mut().request.reply(path, parameters.clone());
            if let Some(reply) = reply {
                response.deliver(reply);
            }
        },
    );
    attempt.pending.borrow_mut().signal = Some(signal);

    let timeout = Rc::clone(&attempt);
    attempt.pending.borrow_mut().timer = Some(glib::timeout_add_local_once(deadline, move || {
        // The firing timer removes itself; don't remove its ID again.
        timeout.pending.borrow_mut().timer.take();
        timeout.finish(Err("Screenshot portal timed out waiting for a response".into()), true);
    }));

    let opts = glib::VariantDict::new(None);
    opts.insert("handle_token", &token);
    opts.insert("interactive", &false);
    let args = glib::Variant::tuple_from_iter([String::new().to_variant(), opts.end()]);
    conn.call(
        Some(service), DESKTOP, SCREENSHOT, "Screenshot", Some(&args),
        Some(glib::VariantTy::new("(o)").expect("type")),
        gio::DBusCallFlags::NONE, 30_000, gio::Cancellable::NONE,
        move |reply| {
            let value = match reply {
                Ok(v) => v,
                Err(e) => return attempt.finish(Err(format!("Screenshot portal: {e}")), true),
            };
            let Some((path,)) = value.get::<(ObjectPath,)>() else {
                return attempt.finish(Err("Screenshot portal returned no request handle".into()), true);
            };
            let bound = attempt.pending.borrow_mut().request.bind(path.as_str());
            match bound {
                Ok(Bind::Response(response)) => attempt.deliver(response),
                Ok(Bind::Waiting) => {}
                Ok(Bind::CloseLate) => attempt.close(path.as_str()),
                Err(()) => attempt.finish(Err("Screenshot portal returned an unrelated request handle".into()), true),
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn portal_response_requires_a_success_code_and_a_string_uri() {
        let fields = HashMap::from([("uri".to_owned(), "file:///clean.png".to_variant())]);
        assert_eq!(decode_response(&(0u32, fields.clone()).to_variant()).as_deref(), Ok("file:///clean.png"));
        assert_eq!(decode_response(&(1u32, fields).to_variant()).unwrap_err(), "Screenshot was declined");
        let empty: HashMap<String, glib::Variant> = HashMap::new();
        assert!(decode_response(&(0u32, empty).to_variant()).is_err());
        assert!(decode_response(&"not a response".to_variant()).is_err());
    }

    #[test]
    #[ignore = "run under dbus-run-session; no graphical session or real portal is used"]
    fn portal_deadline_closes_actual_handle_and_next_capture_ignores_late_response() {
        let conn = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).unwrap();
        // Address the fake service by its unique name so the real portal is never used.
        let service = conn.unique_name().unwrap().to_string();
        let first = "/org/freedesktop/portal/desktop/request/legacy_first";
        let retry = "/org/freedesktop/portal/desktop/request/legacy_retry";
        let interface = |xml: &str, name: &str| gio::DBusNodeInfo::for_xml(xml).unwrap().lookup_interface(name).unwrap();
        let screenshot = interface(
            r#"<node><interface name="org.freedesktop.portal.Screenshot"><method name="Screenshot">
              <arg type="s" direction="in"/><arg type="a{sv}" direction="in"/>
              <arg type="o" direction="out"/></method></interface></node>"#,
            SCREENSHOT,
        );
        let request = interface(
            r#"<node><interface name="org.freedesktop.portal.Request"><method name="Close"/></interface></node>"#,
            REQUEST,
        );
        let closed = Rc::new(Cell::new(0));
        let observed = Rc::clone(&closed);
        let r = conn.register_object(first, &request).method_call(move |_, _, _, _, _, _, invocation| {
            observed.set(observed.get() + 1);
            invocation.return_value(None);
        }).build().unwrap();

        let attempts = Rc::new(Cell::new(0));
        let calls = Rc::clone(&attempts);
        let s = conn.register_object(DESKTOP, &screenshot).method_call(move |conn, sender, _, _, _, _, invocation| {
            calls.set(calls.get() + 1);
            let path = if calls.get() == 1 {
                first // Deliberately never sends its response within the deadline.
            } else {
                for (path, uri) in [(first, "file:///old.png"), (retry, "file:///retry.png")] {
                    let fields = HashMap::from([("uri".to_owned(), uri.to_variant())]);
                    conn.emit_signal(sender, path, REQUEST, "Response", Some(&(0u32, fields).to_variant())).unwrap();
                }
                retry // Both signals precede the authoritative method reply.
            };
            invocation.return_value(Some(&(ObjectPath::try_from(path).unwrap(),).to_variant()));
        }).build().unwrap();

        let results = Rc::new(RefCell::new(Vec::new()));
        let outcomes = Rc::clone(&results);
        let next = conn.clone();
        let loop_ = glib::MainLoop::new(None, false);
        let done = loop_.clone();
        let retry_service = service.clone();
        start(&conn, &service, Duration::from_millis(150), Box::new(move |first_result| {
            outcomes.borrow_mut().push(first_result);
            start(&next, &retry_service, Duration::from_secs(2), Box::new(move |next_result| {
                outcomes.borrow_mut().push(next_result);
                done.quit();
            }));
        }));
        loop_.run();

        assert_eq!(attempts.get(), 2);
        assert_eq!(closed.get(), 1);
        let results = results.borrow();
        assert_eq!(results.len(), 2);
        assert!(results[0].as_ref().unwrap_err().contains("timed out"));
        assert_eq!(results[1].as_ref().unwrap(), "file:///retry.png");
        conn.unregister_object(s).unwrap();
        conn.unregister_object(r).unwrap();
    }
}
