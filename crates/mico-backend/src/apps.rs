//! Applications as backends that capture per process see them (Core Audio process taps;
//! WASAPI process loopback on Windows works the same way): the processes that play audio,
//! grouped into the apps the user knows.
//!
//! A browser or a chat app plays from helper processes (WebKit's GPU process, "Chrome
//! Helper"), so the platform code names each process after the app responsible for it; here
//! they are grouped by that name. Pure: tested on every platform.

use crate::Application;

/// One process that uses audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioProcess {
    /// The platform's handle for it (a Core Audio process object, a Windows process id).
    pub object: u32,
    /// The app it belongs to, as the user would name it ("Safari", "Google Chrome").
    pub app: String,
    /// Playing audio now.
    pub playing: bool,
}

/// The id an app gets: stable across restarts of the app and of Mico.
pub fn application_id(app: &str) -> String {
    format!("app:{app}")
}

/// The apps that play audio now, one entry each, by name.
pub fn applications(processes: &[AudioProcess]) -> Vec<Application> {
    let mut names: Vec<&str> = processes
        .iter()
        .filter(|p| p.playing && !p.app.trim().is_empty())
        .map(|p| p.app.as_str())
        .collect();
    names.sort_unstable();
    names.dedup();
    names
        .into_iter()
        .map(|name| Application {
            id: application_id(name),
            name: name.to_owned(),
            title: None,
        })
        .collect()
}

/// Every process of `source`'s app, playing or not (a tap set up now catches it when it starts),
/// sorted.
pub fn objects_of(processes: &[AudioProcess], source: &Application) -> Vec<u32> {
    let mut v: Vec<u32> = processes
        .iter()
        .filter(|p| application_id(&p.app) == source.id)
        .map(|p| p.object)
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// The app a process belongs to, from the path of the executable responsible for it: the
/// outermost `.app` bundle's name, else the executable's file name.
pub fn app_name_from_path(path: &str) -> Option<String> {
    let bundle = path
        .split('/')
        .find_map(|part| part.strip_suffix(".app"))
        .filter(|name| !name.is_empty());
    let name = bundle.or_else(|| path.rsplit('/').next().filter(|n| !n.is_empty()))?;
    Some(name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(object: u32, app: &str, playing: bool) -> AudioProcess {
        AudioProcess {
            object,
            app: app.into(),
            playing,
        }
    }

    #[test]
    fn helpers_group_under_their_app_and_only_players_are_listed() {
        let procs = [
            p(10, "Safari", false),
            p(11, "Safari", true),
            p(12, "Music", false),
            p(13, "Google Chrome", true),
            p(14, "Google Chrome", true),
        ];
        let apps = applications(&procs);
        let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Google Chrome", "Safari"]);
        assert_eq!(apps[1].id, "app:Safari");
        // a tap takes every process of the app, playing or not
        assert_eq!(objects_of(&procs, &apps[1]), [10, 11]);
        let music = Application {
            id: application_id("Music"),
            name: "Music".into(),
            title: None,
        };
        assert_eq!(objects_of(&procs, &music), [12]);
    }

    #[test]
    fn names_come_from_the_outermost_bundle() {
        assert_eq!(
            app_name_from_path(
                "/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Framework.framework/Helpers/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper"
            )
            .as_deref(),
            Some("Google Chrome")
        );
        assert_eq!(
            app_name_from_path("/Applications/Safari.app/Contents/MacOS/Safari").as_deref(),
            Some("Safari")
        );
        assert_eq!(
            app_name_from_path("/usr/bin/afplay").as_deref(),
            Some("afplay")
        );
        assert_eq!(app_name_from_path(""), None);
    }
}
