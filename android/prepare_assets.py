"""Copies the firmware panel (src/web_index.html) into the APK assets with Android tweaks."""
import sys
src, dst = sys.argv[1], sys.argv[2]
s = open(src, encoding="utf-8").read()
def R(a, b):
    global s
    assert s.count(a) == 1, a[:60]
    s = s.replace(a, b)
R('<link rel="manifest" href="/manifest.json" />', '<script src="android-ble.js"></script>')
R("(domyślnie <b>123456</b>, zmienisz go w zakładce Pojazd). Aplikacja działa w Chrome na Androidzie.",
  "(domyślnie <b>123456</b>, zmienisz go w zakładce Pojazd).")
R("</script>\n</body>", """</script>
  <script>
    // Android app: save CSV logs through the system "Save as" dialog instead of a browser download.
    if (window.AndroidBle) {
      triggerBrowserDownload = function (filename, csvText) { window.AndroidBle.saveFile(filename, csvText); };
      const pwa = document.getElementById("pwa-install-btn");
      if (pwa) pwa.remove();
    }
  </script>
</body>""")
open(dst, "w", encoding="utf-8").write(s)
print("assets ok")
