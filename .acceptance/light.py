"""Give Terminal.app a black-on-white profile and make it the default (not running now)."""
import AppKit, Foundation, time
def color(v):
    c = AppKit.NSColor.colorWithCalibratedRed_green_blue_alpha_(v, v, v, 1)
    return Foundation.NSKeyedArchiver.archivedDataWithRootObject_requiringSecureCoding_error_(c, False, None)[0]
u = Foundation.NSUserDefaults.standardUserDefaults(); n = "com.apple.Terminal"
d = dict(u.persistentDomainForName_(n) or {}); s = dict(d.get("Window Settings", {}))
print("default", d.get("Default Window Settings"), "profiles", sorted(s))
s["acc-light"] = {"name": "acc-light", "type": "Window Settings", "ProfileCurrentVersion": 2.07, "BackgroundColor": color(1.0), "TextColor": color(0.0),
                  "TextBoldColor": color(0.0), "CursorColor": color(0.5), "columnCount": 120, "rowCount": 30}
d["Window Settings"] = s; d["Default Window Settings"] = d["Startup Window Settings"] = "acc-light"
u.setPersistentDomain_forName_(d, n); u.synchronize(); time.sleep(1)
