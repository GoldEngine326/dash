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
      // App version + manual update check (updates come from GitHub Releases).
      const rb = document.getElementById("restart-btn");
      if (rb && window.AndroidBle.appVersion) {
        const card = document.createElement("div");
        card.className = "card";
        card.innerHTML = '<h2>Aplikacja</h2><p class="hint">Wersja aplikacji: <b>v' + window.AndroidBle.appVersion() +
          '</b>. Aplikacja sama sprawdza nowe wydania na GitHubie przy uruchomieniu.</p>' +
          '<button type="button" class="secondary" onclick="window.AndroidBle.checkUpdate()">⬇️ Sprawdź aktualizacje</button>';
        rb.parentElement.after(card);
      }
    }
  </script>
</body>""")
open(dst, "w", encoding="utf-8").write(s)
print("assets ok")
