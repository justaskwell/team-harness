//! Translate the same normalized expression without silently narrowing it.
use super::Calendar;

pub(super) struct Definition<'a> {
    pub label: &'a str,
    pub argv: [&'a str; 5],
    pub home: &'a str,
    pub path: &'a str,
    pub calendar: Calendar,
}

#[cfg(any(target_os = "macos", test))]
impl Definition<'_> {
    fn calendar_xml(&self, index: usize, row: &str, out: &mut String) {
        const KEYS: [&str; 5] = ["Minute", "Hour", "Day", "Month", "Weekday"];
        if index == KEYS.len() {
            out.push_str("<dict>");
            out.push_str(row);
            out.push_str("</dict>\n");
        } else if let Some(numbers) = self.calendar.restricted(index) {
            let key = KEYS[index];
            for n in numbers {
                let item = format!("{row}<key>{key}</key><integer>{n}</integer>");
                self.calendar_xml(index + 1, &item, out);
            }
        } else {
            self.calendar_xml(index + 1, row, out);
        }
    }

    pub fn plist(&self, legacy: bool) -> String {
        let pin = if legacy {
            "<key>TH_AUTO_UPDATE</key><string>0</string>\n"
        } else {
            ""
        };
        let escape = |s: &str| {
            s.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        };
        let label = self.label;
        let home = escape(self.home);
        let path = escape(self.path);
        let args = self
            .argv
            .map(|s| format!("<string>{}</string>", escape(s)))
            .join("\n");
        let mut rows = String::new();
        self.calendar_xml(0, "", &mut rows);
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
<key>Label</key><string>{label}</string>
<key>ProgramArguments</key><array>
{args}
</array>
<key>EnvironmentVariables</key>
<dict>
<key>HOME</key><string>{home}</string>
<key>PATH</key><string>{path}</string>
{pin}</dict>
<key>StartCalendarInterval</key><array>
{rows}</array>
</dict>
</plist>
"#
        )
    }
}

#[cfg(any(not(target_os = "macos"), test))]
impl Definition<'_> {
    fn on_calendar(&self) -> String {
        const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        let values = |i| {
            self.calendar.restricted(i).map_or_else(
                || "*".to_owned(),
                |v| {
                    v.iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(",")
                },
            )
        };
        let day = self.calendar.restricted(4).map_or_else(String::new, |ds| {
            let names = ds
                .iter()
                .map(|&d| DAYS[d as usize])
                .collect::<Vec<_>>()
                .join(",");
            format!("{names} ")
        });
        format!(
            "{day}*-{}-{} {}:{}:00",
            values(3),
            values(2),
            values(1),
            values(0)
        )
    }

    pub fn units(&self, legacy: bool) -> [String; 2] {
        let pin = if legacy { r#""TH_AUTO_UPDATE=0" "# } else { "" };
        let escape = |s: &str| {
            s.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('%', "%%")
        };
        let home = escape(self.home);
        let path = escape(self.path);
        // A leading colon in ExecStart disables variable substitution.
        let args = self
            .argv
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let prefix = if i == 0 { ":" } else { "" };
                format!("\"{prefix}{}\"", escape(s))
            })
            .collect::<Vec<_>>()
            .join(" ");
        let header = format!(
            "[Unit]\nDescription=Team Harness {} {}\n",
            self.label, self.argv[4]
        );
        let service = format!(
            "{header}\n[Service]\nType=oneshot\nEnvironment={pin}\"HOME={home}\" \"PATH={path}\"\nExecStart={args}\n"
        );
        let expression = self.on_calendar();
        let timer = format!(
            "{header}\n[Timer]\nOnCalendar={expression}\nAccuracySec=1s\n\n[Install]\nWantedBy=timers.target\n"
        );
        [service, timer]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_wakeup_rendered_on_both_platforms() {
        let job = Definition {
            label: "io.teamharness.schedule.test",
            argv: [
                "/tmp/Th & Co/50%/th",
                "__schedule-worker",
                "id",
                "checks/do-task",
                "revision",
            ],
            home: "/tmp/Th & Co/50%",
            path: "/usr/bin:/bin",
            calendar: Calendar::parse("0,30 9-10 * * 1-5").unwrap(),
        };
        let xml = job.plist(false);
        assert!(!xml.contains("TH_AUTO_UPDATE"));
        assert!(
            job.plist(true)
                .contains("<key>TH_AUTO_UPDATE</key><string>0</string>")
        );
        assert_eq!(xml.matches("<key>Minute</key>").count(), 20);
        assert_eq!(xml.matches("<key>Weekday</key>").count(), 20);
        assert!(!xml.contains("<key>Day</key>"));
        assert!(xml.contains("/tmp/Th &amp; Co/50%/th"));
        assert!(xml.contains("<string>checks/do-task</string>"));
        #[cfg(target_os = "macos")]
        {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("check.plist");
            std::fs::write(&path, super::super::stamp(job.label, &xml)).unwrap();
            let response = crate::runtime::output(
                std::process::Command::new("/usr/bin/plutil")
                    .arg("-lint")
                    .arg(&path),
                5,
                4096,
            )
            .unwrap();
            assert!(response.status.success(), "{response:?}");
        }
        let [service, timer] = job.units(false);
        assert!(!service.contains("TH_AUTO_UPDATE"));
        assert!(job.units(true)[0].contains(r#"Environment="TH_AUTO_UPDATE=0" "HOME="#));
        assert!(service.contains(r#"":/tmp/Th & Co/50%%/th""#));
        assert!(timer.contains("OnCalendar=Mon,Tue,Wed,Thu,Fri *-*-* 9,10:0,30:00"));
        let job = Definition {
            calendar: Calendar::parse("*/30 * * * *").unwrap(),
            ..job
        };
        assert_eq!(job.on_calendar(), "*-*-* *:0,30:00");
        assert_eq!(job.plist(false).matches("<key>Minute</key>").count(), 2);
    }
}
