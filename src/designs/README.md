# Designy Dashboardu (`uadash-rs/src/designs/`) — Przewodnik dla Agenta

Ten katalog zawiera wszystkie układy graficzne ekranu (`display_design`) dla **Waveshare ESP32-S3-Touch-LCD-7** ($800 \times 480$, RGB565, 8 MB Octal PSRAM, 16 MB Flash). Dokument opisuje architekturę modułu designów, zasady dodawania/edycji układów oraz dokładną procedurę kompilacji, wgrywania (flashowania) i testowania firmware na płytce.

---

## 1. Struktura katalogu i dostępne designy

| Plik | `display_design` | Nazwa w Web UI | Dolny pasek (`has_bottom_band`) | Dekoracja tła (`decorate_backdrop`) | Opis układu |
| :--- | :---: | :--- | :---: | :---: | :--- |
| `mod.rs` | — | — | — | — | Rejestr designów (`DESIGN_COUNT`, `MAX_DESIGN_ID`), `has_bottom_band`, `decorate_backdrop`, `render_frame` |
| `classic.rs` | `0` | `Klasyczny` | Tak | Brak (gładkie tło) | Płynna wstęga RPM u góry (`update_rpm_ribbon`), rząd prędkość · bieg · RPM, 6 pionowych kart `TileKind::Column` w jednym rzędzie |
| `analog.rs` | `1` | `Analogowy` | Tak | Brak | Jeden centralny zegar: zewnętrzny pierścień RPM + wewnętrzny pierścień prędkości (`ArcGauge`), bieg i prędkość w tarczy, RPM pod zegarem, 3 + 3 karty `TileKind::Value` po bokach |
| `digital_hud.rs` | `2` | `Cyfrowy HUD` | Nie (pełna wysokość) | Tak (`decorate_backdrop`: linia podziału) | Pionowa, zwężająca się kolumna segmentów RPM ze skalą po lewej, bieg / prędkość / RPM w środku, `2x3` karty `TileKind::Value` po prawej |
| `racing_gt.rs` | `3` | `Wyścigowy GT` | Nie (pełna wysokość) | Tak (`decorate_backdrop`: ciemny panel z akcentowym paskiem na skośnej krawędzi, separatory listy) | 6-wierszowa lista kanałów `TileKind::List` po lewej + panel po prawej (ogromna prędkość, zaokrąglony słupkowy RPM, `PEAK` km/h, tarcza biegu) |
| `prototype.rs` | `4` | `Prototyp` | Nie (pełna wysokość) | Tak (gniazda diod, tor linii RPM, panel środkowy z pierścieniem) | 15 okrągłych diod shift-light + cienka linia RPM, bieg w pierścieniu, prędkość i RPM w środkowym panelu, 3 + 3 karty `TileKind::Value` |
| `arc_hud.rs` | `5` | `Łuk HUD` | Nie (pełna wysokość) | Tak (szyna nad łukiem) | Segmentowy łuk RPM przez całą szerokość (wycinki dużego okręgu, AA bez trygonometrii na piksel), RPM pod szczytem łuku, duży pochyły bieg, pochylona tablica prędkości, `2x3` karty `TileKind::Linear` |
| `classic_old.rs` | `6` | `Klasyczny (oryginał)` | Tak | Brak (splot karbonowy) | Oryginalny układ: wstęga RPM, duży bieg + prędkość w centrum, `2x3` kafelki `TileKind::AduLinear` |
| `analog_old.rs` | `7` | `Zegary Analogowe (oryginał)` | Tak | Brak | Oryginalne dwa zegary obok siebie (`ArcGauge` przestawiany przez `set_geometry` w `rebuild_caches`), 2 `AduValue` + 4 `AduLinear` |
| `digital_hud_old.rs` | `8` | `Cyfrowy HUD (oryginał)` | Nie | Tak (ukośny pas i linia cięcia) | Oryginalna rampa RPM „swoosh”, pochylona tablica prędkości, `2x3` `AduLinear` |
| `racing_gt_old.rs` | `9` | `Wyścigowy GT (oryginał)` | Nie | Tak (panel akcentowy z rastrem kropek) | Oryginalny żółty panel prędkości po lewej + lista kanałów po prawej |
| `classic_gauges.rs` | `10` | `Zegary klasyczne` | Nie | Tak (tarcze z podziałką i cyframi rysowane w tle) | Retro lata 80: dwa zegary z kremowymi wskazówkami, kreskowane pole czerwone, bębenkowa prędkość i bieg w okienku LCD, 6 kompaktowych kafelków w środku |
| `digital_lcd.rs` | `11` | `Cyfrowy LCD` | Nie | Tak (niezapalony pasek, podziałka, okienka LCD z cieniem segmentów) | Podświetlany LCD z lat 80: zakrzywiony pasek obrotów, prędkość 7-segmentowa, słupek dla slotu 1, lampki alarmów, przebieg, trip, okno MFA przełączające sloty 2–6, cyfrowe obroty i bieg |

Designy `6..9` (`designs::is_original`) zachowują oryginalny wygląd: tło z karbonu, jasnoszare nieaktywne segmenty i akcentowy dolny pasek ODO/TRIP/CAN.

Kolor paska RPM: gdy `DashConfig::rpm_gradient` jest włączone, każdy design koloruje zapalone segmenty przez `Theme::rpm_col(t)` (`t` = pozycja na całej skali 0..max RPM, przejście `rpm_color_lo` (kolor startowy) → `rpm_color_hi` (kolor końcowy)); miganie shift-light nadal używa koloru ostrzeżenia.

---

## 2. Jak dodać nowy design (checklista krok po kroku)

1. **Utwórz moduł designu `src/designs/<nazwa>.rs`**:
   - Zaimplementuj `#[inline(never)] pub(crate) fn render_frame(fb: &mut [u16], fonts: &DashFonts, th: &Theme, st: &mut FbState, full: bool, f: &Frame, cursor: &mut usize)`.
   - Jeśli układ rysuje statyczne tło inne niż standardowy splot karbonowy, dodaj również `#[inline(never)] pub(crate) fn decorate_backdrop(buf: &mut [u16], th: &Theme)`.
2. **Zarejestruj design w `src/designs/mod.rs`**:
   - Dodaj `pub mod <nazwa>;`.
   - Zwiększ `pub const DESIGN_COUNT: u8 = ...;` (`MAX_DESIGN_ID` aktualizuje się automatycznie, a `DashConfig::sanitize()` w `src/state.rs` używa `crate::designs::MAX_DESIGN_ID`).
   - Zaktualizuj `has_bottom_band(design)`, jeśli nowy design ma wyświetlać dolny pasek ODO/TRIP/CAN (`BAND_Y = 420..480`).
   - Dodaj gałąź w `decorate_backdrop(...)` (jeśli dotyczy) oraz w `render_frame(...)`.
3. **Zaktualizuj interfejs WWW w `src/web_index.html`**:
   - Dodaj kartę wyboru `.design-card[data-design="<id>"]` w sekcji `Design Wyświetlacza` (panel `Ekran`).
   - Dodaj przycisk `.design-pill[data-design="<id>"]` w sekcji `Układ Zegarów` (zakładka `Wygląd`).
   - Dopisz nazwę do tablicy `DESIGN_NAMES`.
   - Zaktualizuj limit w `syncDesignSelectionUi(designId)` (obecnie `Math.min(3, ...)`) oraz opisy slotów w `getSlotLayoutMeta(design)`, jeśli układ kafelków odbiega od standardowego `2x3`.
4. **Opcjonalnie wygeneruj nowe fonty**:
   - Skrypt `tools/gen_fonts.py` generuje binarne fonty `.fnt` (format LVGL 4-bpp bez kompresji) z plików `Roboto-*.ttf`:
     ```powershell
     python tools/gen_fonts.py <katalog_z_Roboto_ttf>
     ```
   - Nowy plik `.fnt` osadź przez `include_bytes!("fonts/...")` w `src/ui.rs` i załaduj w `DashFonts::load()`.

---

## 3. Wspólne API renderera (`crate::ui` i `crate::board`)

- **Bufor ramki**: `fb: &mut [u16]` o wymiarach `LCD_WIDTH = 800` × `LCD_HEIGHT = 480` w formacie RGB565 (`crate::state::rgb888_to_565(r, g, b)`).
- **Stan klatki (`Frame`)**:
  - `cfg: &DashConfig`, `smooth_rpm: f32`, `smooth_speed: f32`, `disp_rpm: u32`, `disp_speed: u32`, `peak_speed: u32`, `gear: i8` (`-1` = `R`, `0` = `N`, `1..=8`), `egt_alarm: bool`, `shift_active: bool`, `shift_flash: bool`.
- **Paleta (`Theme`)**:
  - `bg`, `face`, `text`, `dim`, `line`, `accent`, `warn`, `unlit`, `unlit_red`, `flash`, oraz helper kontrastu `ink_for(fill)`.
- **Fonty (`DashFonts`)**:
  - `speed_xl` (~124 px), `speed` (~78 px), `speed_md` (~58 px),
  - `gear` (~160 px heavy italic), `gear_hud` (~110 px heavy italic), `gear_md` (~100 px heavy italic), `gear_round` (~61 px upright bold),
  - `num` (~42 px), `num_md` (~29 px), `label` (22 px), `small_bold` (17 px), `small` (16 px).
- **Tło i widżety**:
  - `fonts.bg.fill(fb, x, y, w, h)` — błyskawiczne przywrócenie fragmentu statycznego tła z PSRAM (`memcpy`).
  - `TileRect` / `TileKind` (`Linear`, `Value`, `List`) + `tile(...)` i `update_tiles(fb, fonts, th, st, full, f, &rects, cursor)` (aktualizuje do 2 zmienionych kafelków na klatkę metodą round-robin, albo wszystkie 6 przy `full == true`).
  - `update_rpm_ribbon` + `draw_ribbon_bezel` (płynna wstęga RPM), `ArcGauge` (segmentowy łuk z listą pikseli w PSRAM), `draw_gear`, `draw_value_unit_centered`.
- **Prymitywy i tekst**:
  - `StackStr::<N>`, `make_alpha_lut(bg, fg)`, `LvFont::draw_str_lut` / `draw_str_split` / `draw_str_centered_lut` / `draw_str_right_lut` / `measure_str`.
  - `fill_rect`, `fill_circle`, `draw_circle_ring`, `draw_arc_ring`, `draw_tapered_line_aa`, `lerp_rgb565`, `scale_rgb565`, `format_gear_str`, `gear_fg_color`.

---

## 4. Krytyczne ograniczenia sprzętowe i kompilatora

1. **Podwójne buforowanie ping-pong (`[FbState; 2]`)**:
   - Hardware przełącza dwa niezależne bufory ramki w PSRAM. Każdy z nich ma własny `FbState` (`st`).
   - Zawsze warunek przerysowania pisz jako `if full || st.<pole> != f.<pole>` i po narysowaniu zapisz `st.<pole> = f.<pole>`. W przeciwnym razie obraz będzie migotać naprzemiennie między buforami co klatkę!
2. **Strefa alarmu EGT (`BAND_Y = 420..480`)**:
   - Gdy `f.egt_alarm == true`, `ui.rs` rysuje na dole pulsujący baner `EGT ALARM` we **wszystkich** designach (również gdy `has_bottom_band == false`).
   - Jeśli design rysuje własne elementy poniżej `y = 420` (np. `PEAK` w `racing_gt.rs`), musi pomijać ich rysowanie przy `f.egt_alarm` (`if !f.egt_alarm { ... }`). `update_tiles` pomija kafelki zachodzące na `BAND_Y` automatycznie.
3. **Zero alokacji i mały stos (`ui_core1` = 16 KB)**:
   - W pętli renderowania nie używaj `String`, `format!` ani lokalnych `Vec` — używaj `StackStr::<N>` oraz `core::fmt::Write`.
   - Duże tablice cache (> 512 B) alokuj jednorazowo w `DashFonts::load()` / `rebuild_caches()`, aby ESP-IDF umieścił je w 8 MB Octal PSRAM zamiast wewnętrznego SRAM (który jest krytyczny dla DMA LCD i Wi-Fi).
4. **Bug backendu Xtensa LLVM (`Cannot select PCREL_WRAPPER`)**:
   - Trzymaj funkcje pomocnicze ze stałymi `f32` lub dużymi blokami renderującymi z atrybutem `#[inline(never)]` (patrz `ar_ends`, `draw_ar_segment` w `arc_hud.rs`).
   - Nie usuwaj `opt-level = "s"` z `Cargo.toml` ani `-C llvm-args=-vectorize-slp=false` z `.cargo/config.toml`.
5. **Wydajność (~49 FPS zablokowane na VSYNC)**:
   - Zero funkcji trygonometrycznych (`sin`/`cos`/`atan2`/`sqrt`) na pojedynczym pikselu w pętli klatki — ciężką geometrię prekomputuj przy starcie lub przy `full == true`.
   - Do tekstu na jednolitym tle używaj `make_alpha_lut` + `draw_str_*` (renderowanie write-only bez odczytów RMW z PSRAM).

---

## 5. Budowanie, wgrywanie i uruchamianie na płytce (`Waveshare ESP32-S3-Touch-LCD-7`)

### Konfiguracja środowiska w repozytorium
Projekt jest już skonfigurowany w `uadash-rs/`:
- `rust-toolchain.toml`: `channel = "esp"` (toolchain Xtensa dla ESP32-S3).
- `.cargo/config.toml`:
  - `target = "xtensa-esp32s3-espidf"`
  - `target-dir = "C:/t"` — **celowo krótka ścieżka na Windows**, aby CMake/Ninja w `esp-idf-sys` nie przekroczyły limitu `MAX_PATH` (260 znaków).
  - `ESP_IDF_VERSION = "v5.2.2"`
  - `ESP_IDF_TOOLS_INSTALL_DIR = "custom:C:/e"`
  - `LIBCLANG_PATH = "C:/Users/ZlyKo/.rustup/toolchains/esp/xtensa-esp32-elf-clang/esp-clang/bin/libclang.dll"`
  - `runner = "espflash flash --monitor"`
- `sdkconfig.defaults`: 8 MB OPI PSRAM (`CONFIG_SPIRAM_MODE_OCT=y`), 16 MB Flash (`CONFIG_ESPTOOLPY_FLASHSIZE_16MB=y`), `CONFIG_SPIRAM_FETCH_INSTRUCTIONS=y`, `CONFIG_SPIRAM_RODATA=y`, izolacja Wi-Fi/lwIP na Core 0, konsola po **UART0**.

### Podłączenie USB (bardzo ważne!)
Na płytce **Waveshare ESP32-S3-Touch-LCD-7** znajdują się dwa porty USB-C:
- Podłącz kabel do portu **UART** (mostek **CH343** na `GPIO43`/`GPIO44`) — przez niego odbywa się flashowanie i logi szeregowe (`CONFIG_ESP_CONSOLE_UART_DEFAULT=y`).
- **Nie** używaj natywnego portu USB (`GPIO19`/`GPIO20`), ponieważ podczas startu ekspander CH422G ustawia `EXIO5 = HIGH` (`CAN_SEL`), przełączając te piny na transceiver CAN, a `CONFIG_ESP_CONSOLE_USB_SERIAL_JTAG=n` wyłącza konsolę USB-JTAG.
- Jeśli `espflash` nie może zsynchronizować się z bootloaderem: przytrzymaj przycisk **BOOT**, wciśnij i puść **RESET**, a następnie puść **BOOT**.

### Komendy budowania (katalog roboczy: `uadash-rs/`)
```powershell
cd C:\Users\ZlyKo\Downloads\car_dashboard\uadash-rs

# Szybkie sprawdzenie typów i kompilacji bez pełnego linkowania:
cargo check --release

# Pełna kompilacja firmware (zawsze używaj --release; target-dir = C:/t):
cargo build --release
```
Gotowy plik ELF powstaje tutaj:
`C:\t\xtensa-esp32s3-espidf\release\uadash-rs`

> **Uwaga dla agenta**: Ponieważ `.cargo/config.toml` zapisuje artefakty w `C:/t` i korzysta z narzędzi w `C:/e` (poza katalogiem roboczym), komenda `cargo` uruchomiona w restrykcyjnym sandboxie może wymagać uruchomienia poza sandboxem.

### Wgrywanie i uruchamianie na płytce
#### Tryb interaktywny (dla użytkownika)
```powershell
cd C:\Users\ZlyKo\Downloads\car_dashboard\uadash-rs
cargo run --release
```

#### Tryb nieinteraktywny (zalecany dla agenta — nie zawiesza się na monitorze)
1. **Wykryj port COM płytki**:
   ```powershell
   espflash list-ports
   # lub w PowerShell:
   Get-CimInstance Win32_SerialPort | Select-Object DeviceID, Description
   ```
2. **Zbuduj i wgraj firmware (bez otwierania monitora)**:
   ```powershell
   cargo build --release
   espflash flash --non-interactive --port COMx --baud 921600 --flash-size 16mb C:/t/xtensa-esp32s3-espidf/release/uadash-rs
   ```
   *(Jeśli chcesz zresetować zapisany przebieg i ustawienia w NVS, dodaj `--erase-data-parts nvs`.)*
3. **Sprawdź logi startowe (uruchamiaj z krótkim limitem czasu po stronie agenta, ponieważ monitor działa w pętli)**:
   ```powershell
   espflash monitor --non-interactive --port COMx --elf C:/t/xtensa-esp32s3-espidf/release/uadash-rs
   ```
   Prawidłowy start wypisuje m.in. `=== Booting uDash-RS for Waveshare ESP32-S3-Touch-LCD-7 ===` oraz `UI rendering loop started on Core 1`.

### Testowanie designów na żywo na płytce
- Po starcie płytka uruchamia sieć Wi-Fi SoftAP:
  - **SSID**: `uDash-S3`
  - **Hasło**: `rusefi1234`
  - **Panel sterowania**: `http://192.168.71.1`
- Do testów na biurku bez podłączonej magistrali CAN włącz **Demo Mode** w panelu WWW (symuluje RPM, prędkość, biegi i alarm EGT).
- Zdalna zmiana designu przez HTTP API (po podłączeniu do Wi-Fi `uDash-S3`):
  1. Pobierz aktualną konfigurację: `GET http://192.168.71.1/api/config`
  2. Zmień pole `"display_design"` (np. `0`, `1`, `2`, `3`)
  3. Wyślij zaktualizowany JSON przez `POST http://192.168.71.1/api/config` — ekran przełączy layout natychmiast i zapisze wybór w NVS.
