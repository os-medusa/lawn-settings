//! Optional desktop appearance. Without an owner, or while waiting for a
//! reply, use the platform's light/dark mode and the Toolkit's icon lookup.
use gpui::{App, Global, WindowAppearance};
use lawn_toolkit::{
    base::{
        dbus::{Bus, Connection},
        dbus_types::VariantMap,
    },
    ui::{
        appearance::{AppearanceWatcher, SERVICE, theme_from_properties},
        theme::Theme,
    },
};

#[derive(Default)]
struct Overrides(Option<VariantMap>);
impl Global for Overrides {}

pub(crate) fn sync(appearance: WindowAppearance, cx: &mut App) {
    let fallback = if matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    ) {
        Theme::dark()
    } else {
        Theme::light()
    };
    let next = match &cx.global::<Overrides>().0 {
        None => fallback,
        Some(props) => theme_from_properties(&fallback, props),
    };
    if Theme::current(cx) != &next {
        Theme::set_current(next, cx);
    }
}

pub(crate) fn install(cx: &mut App) {
    cx.set_global(Overrides::default());
    sync(cx.window_appearance(), cx);
    cx.spawn(async |cx| {
        let Ok(bus) = Connection::open(Bus::Session).await else {
            return;
        };
        let (send, owners) = async_channel::bounded(1);
        let Ok(_subscription) = bus
            .watch_name(SERVICE, move |owner| {
                let _ = send.force_send(owner.to_owned());
            })
            .await
        else {
            return;
        };

        let apply = |cx: &mut gpui::AsyncApp, props| {
            cx.update(|cx| {
                cx.global_mut::<Overrides>().0 = props;
                sync(cx.window_appearance(), cx);
            });
        };
        let mut owner = owners.recv().await;
        while let Ok(name) = owner {
            apply(cx, None);
            if name.is_empty() {
                owner = owners.recv().await;
                continue;
            }
            let Ok(watch) = AppearanceWatcher::new(&bus).await else {
                owner = owners.recv().await;
                continue;
            };
            // A new service owner supersedes a pending GetAll from the old one.
            loop {
                let next = futures_lite::future::or(async { Err(owners.recv().await) }, async {
                    Ok(watch.wait_for_settings().await)
                })
                .await;
                match next {
                    Err(next) => {
                        owner = next;
                        break;
                    }
                    Ok(Ok(props)) => apply(cx, Some(props)),
                    Ok(Err(_)) => {
                        apply(cx, None);
                        owner = owners.recv().await;
                        break;
                    }
                }
            }
        }
        apply(cx, None);
    })
    .detach();
}

#[cfg(all(test, feature = "visual-capture"))]
pub(crate) fn install_fixture(cx: &mut App) {
    cx.set_global(Overrides::default());
}
