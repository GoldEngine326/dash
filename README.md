# uDash-RS (`ESP32-S3-Touch-LCD-7`)

Zoptymalizowana wersja dashboardu samochodowego w **Rust (`esp-idf`)** stworzona na bazie [`rusefi/uaDASH`](https://github.com/rusefi/uaDASH) dla płytki **Waveshare ESP32-S3-Touch-LCD-7** ($800 \times 480$ RGB565, 8 MB Octal PSRAM, 16 MB Flash).

> **Agencie AI / developerze:** zanim cokolwiek dodasz lub zmienisz, przeczytaj sekcję [**Przewodnik dla agentów — dodawanie nowych funkcji**](#przewodnik-dla-agentów--dodawanie-nowych-funkcji). Jeśli pracujesz nad wyglądem ekranu, przeczytaj też [`src/designs/README.md`](src/designs/README.md).

## Wydanie nowej wersji

Wypchnięcie tagu `vX.Y` (np. `v1.2`) albo opublikowanie wydania na GitHubie uruchamia GitHub Actions
(`.github/workflows/build-apk.yml`), które budują aplikację na Androida i firmware, a potem dołączają je do wydania
jako `uDash-latest.apk` i `uDash-firmware_0x10000.bin`. Aplikacja sama sprawdza najnowsze wydanie i proponuje
aktualizację. Szczegóły i wymagane sekrety: `BLUETOOTH.md`, sekcja 2a.

## Główne cechy architektury

1. **Jeden ultra-płynny ekran bez migotania i tearingu (dedykowany Core 1):**
   - Całkowite pominięcie ciężkiego drzewa widżetów LVGL – bezpośrednie renderowanie do dwóch buforów ramki w PSRAM (`[u16; 800 * 480]`) z obsługą 16-liniowego *Bounce Buffera* w wewnętrznym SRAM (`src/board.rs`, `src/ui.rs`) oraz sprzętową synchronizacją podmiany bufora w przerwaniu `on_bounce_frame_finish`.
   - Izolacja przerwań LCD `VSYNC` i GDMA `TX_EOF` na **Core 1** (odseparowanych od Wi-Fi SoftAP, lwIP i CAN na Core 0) oraz taktowanie matrycy ST7262 całkowitym dzielnikiem `20 MHz` (`160 MHz / 8`, brak jitteru PCLK, ~49 FPS).
   - Konfiguracja ESP-IDF v5.2.2 `CONFIG_SPIRAM_FETCH_INSTRUCTIONS=y`, `CONFIG_SPIRAM_RODATA=y`, `CONFIG_GDMA_ISR_IRAM_SAFE=y` oraz `CONFIG_LCD_RGB_ISR_IRAM_SAFE=y` gwarantuje, że zapis przebiegu/ustawień do pamięci Flash (NVS) i ruch Wi-Fi nigdy nie blokują pamięci podręcznej ani transferu DMA.

2. **Pełna obsługa specyfiki sprzętowej `ESP32-S3-Touch-LCD-7`:**
   - Inicjalizacja ekspandera I²C **CH422G** (`SDA=GPIO8`, `SCL=GPIO9`, adresy `0x24` i `0x38`) z automatycznym przełączeniem linii **`EXIO5` (`CAN_SEL`) w stan WYSOKI**, co kieruje piny `GPIO19`/`GPIO20` do transceivera CAN.
   - Dekoder ramek **rusEFI Verbose CAN** (500 kbps, bazowe ID `0x200`: `0x201` RPM/VSS, `0x203` MAP/CLT/IAT/Fuel, `0x204` Oil/VBAT, `0x207` AFR/FuelP, `0x209` EGT 1..8), bieg z rusEFI / Ecumaster EMU (`0x604`) lub wyliczany z przełożeń, w pełni konfigurowalna mapa parametrów (do 32, w tym własne) + wbudowany symulator silnika (`Demo Mode`).

3. **Licznik przebiegu (Odometer + Trip) z ochroną pamięci Flash:**
   - Całkowanie prędkości `VSS` z rozdzielczością decymetrową co 100 ms (`src/odometer.rs`).
   - Zapis do NVS następuje co przejechany `1.0 km`, po zgaszeniu silnika (`RPM < 100` przez 2 s) lub natychmiast po wpisaniu nowego przebiegu z telefonu.

4. **Automatyczny logger parametrów (`src/logger.rs`):**
   - Bufor pre-trigger w PSRAM, nagrywanie `PRE` + `ALARM` + `POST` do plików CSV (limit 4 MB w PSRAM, ostatni log kopiowany do NVS, max 12 KB).
   - Wyzwalanie: alarm EGT, EGT lub Shift-Light, próg dowolnego parametru (`param_above` / `param_below`) lub ręcznie z telefonu.

5. **Lokalny serwer Wi-Fi + WebSocket Alarm EGT (`src/web.rs`, `src/web_index.html`):**
   - Płytka uruchamia punkt dostępowy Wi-Fi:
     - **SSID:** `uDash-S3`
     - **Hasło:** `rusefi1234`
     - **Adres panelu:** `http://192.168.71.1`
   - Z poziomu telefonu (PWA) można:
     - Wpisać i zapisać przebieg całkowity (`km`) oraz wyzerować licznik dzienny `TRIP`,
     - Zmienić design ekranu (`src/designs/`), kolory motywu (pasek RPM, ostrzeżenia, cyfry, tło) i jasność podświetlenia,
     - Wybrać dowolne 6 wskaźników pomocniczych wokół prędkościomierza,
     - Edytować mapę parametrów CAN i dodawać własne parametry,
     - Ustawić próg alarmu **EGT**, **Shift-Light RPM**, źródło biegu i przełożenia skrzyni,
     - Przeglądać i pobierać logi CSV,
     - Odbierać na żywo alarm **EGT** przez **WebSocket (`/ws`)** – otwarta strona na telefonie wyświetla czerwony baner alarmowy, włącza sygnał dźwiękowy (Web Audio API) i wibrację.

6. **Aplikacja na telefon przez Bluetooth LE (`src/ble.rs`, `docs/index.html`):**
   - Płytka rozgłasza się jako **`uDash-S3`** (NimBLE, BLE 5). Telefon zostaje w swojej sieci Wi-Fi / LTE, więc nie traci internetu.
   - Aplikacja to ten sam panel co w Wi-Fi (`src/web_index.html`), który poza siecią płytki sam przełącza się na Web Bluetooth. Dostępna jako **aplikacja Android (APK)** z folderu [`android/`](android/) albo jako strona w Chrome na Androidzie (GitHub Pages z folderu [`docs/`](docs/index.html)).
   - Menu: **Wygląd** (design, 6 pól, kolory, jasność), **Adresy CAN** (mapa parametrów, skrzynia biegów), **Ostrzeżenia** (shift-light, alarm EGT, progi min/max dla każdego parametru), **Logi**, **Pojazd** (przebieg, TRIP, demo, Wi-Fi i PIN Bluetooth).
   - Parowanie z PIN-em (domyślnie **`123456`**, `ble_pin` w konfiguracji, `0` = bez PIN-u). Panel Wi-Fi można wyłączyć (`wifi_enabled`); obie zmiany działają po restarcie.
   - **Progi ostrzeżeń** (`warn_lo` / `warn_hi` w `CanParamDef`): kafelek parametru przechodzi na kolor alarmu, gdy wartość wyjdzie poza zakres.
   - Protokół (JSON zakończony `\n`, MTU 247, odpowiedzi i telemetria jako notyfikacje) opisuje komentarz `//!` na górze `src/ble.rs`.

7. **Modułowe designy wyświetlacza (`src/designs/`):**
   - Wszystkie 10 układów ekranu (`classic.rs`, `analog.rs`, `digital_hud.rs`, `racing_gt.rs`, `prototype.rs`, `arc_hud.rs` oraz oryginalne `*_old.rs`) znajdują się w folderze [`src/designs/`](src/designs/README.md).
   - Szczegółowa instrukcja (API renderera, dodawanie designów, ograniczenia, flashowanie nieinteraktywne) znajduje się w [`src/designs/README.md`](src/designs/README.md).

---

## Kompilacja i wgranie na płytkę (Windows / Linux / macOS)

1. Zainstaluj Rust oraz toolchain Xtensa dla ESP32-S3:
   ```powershell
   cargo install espup ldproxy espflash
   espup install
   ```
2. Dostosuj [`.cargo/config.toml`](.cargo/config.toml) do swojej maszyny: `LIBCLANG_PATH` (ścieżka do `libclang` z toolchaina `esp`), `target-dir` (`C:/t`) i `ESP_IDF_TOOLS_INSTALL_DIR` (`C:/e`). Na Windows ścieżki muszą być bardzo krótkie (limit `MAX_PATH` w CMake/Ninja).
3. Skompiluj i wgraj firmware na płytkę podłączoną pod USB (port **UART**, nie natywny USB):
   ```powershell
   cd uadash-rs
   cargo run --release
   ```

Tryb nieinteraktywny (dla agentów), wybór portu USB i rozwiązywanie problemów z bootloaderem opisuje [`src/designs/README.md` → sekcja 5](src/designs/README.md#5-budowanie-wgrywanie-i-uruchamianie-na-płytce-waveshare-esp32-s3-touch-lcd-7).

---

## Przewodnik dla agentów — dodawanie nowych funkcji

### 1. Mapa kodu

| Plik | Rdzeń / wątek | Odpowiedzialność |
| :--- | :--- | :--- |
| [`src/main.rs`](src/main.rs) | `main` | Kolejność startu, tworzenie wątków i przypinanie do rdzeni. |
| [`src/board.rs`](src/board.rs) | Core 1 (LCD), Core 0 (I/O) | Piny, CH422G, panel RGB, bufory ramki, bounce buffer, podświetlenie PWM. |
| [`src/state.rs`](src/state.rs) | współdzielony | `DashConfig` (ustawienia trwałe), `CanParamDef` (mapa CAN), `DashState` (telemetria w atomikach), `TelemetrySnapshot`, logika biegu i alarmu EGT. |
| [`src/can.rs`](src/can.rs) | `can_core0` (Core 0, 250 Hz) | TWAI 500 kbps, dekodowanie ramek, heartbeat `DASH_ALIVE`, symulator Demo Mode. |
| [`src/odometer.rs`](src/odometer.rs) | `odo_core0` (Core 0, 10 Hz) | Całkowanie przebiegu + **`StorageManager`** (cały dostęp do NVS). |
| [`src/logger.rs`](src/logger.rs) | `logger_core0` (Core 0) | Bufor pre-trigger, wyzwalacze, pliki CSV w PSRAM. |
| [`src/web.rs`](src/web.rs) | httpd + `ws_bcast` (Core 0) | Wi-Fi SoftAP (opcjonalny, `wifi_enabled`), endpointy REST, WebSocket, PWA. |
| [`src/touch.rs`](src/touch.rs) | Core 0 | Dotyk GT911 (I2C0, wspólne z CH422G) i gest jasności: przeciągnięcie z górnej krawędzi w dół pokazuje suwak, zapis przez `api::apply_config_value`. Panel rysuje `draw_brightness_panel` w `ui.rs`. |
| [`src/ble.rs`](src/ble.rs) | NimBLE host + `ble_core0` (Core 0) | Bluetooth LE: usługa GATT, parowanie PIN, żądania JSON i telemetria. |
| [`src/api.rs`](src/api.rs) | współdzielony | Logika zapisu konfiguracji, przebiegu i akcji loggera, wspólna dla Wi-Fi i BLE. |
| [`docs/index.html`](docs/index.html) | przeglądarka (GitHub Pages) | Kopia `src/web_index.html` do hostowania aplikacji Bluetooth. |
| [`android/`](android/) | telefon (APK) | Aplikacja Android: WebView z `src/web_index.html` + natywny most BLE (`android-ble.js`, `MainActivity.java`), aktualizacje z GitHub Releases (`Updater.java`, `ApkProvider.java`). Budowanie: `android/build.sh`, wydania: `.github/workflows/build-apk.yml`. |
| [`src/web_index.html`](src/web_index.html) | przeglądarka | Cały panel WWW (HTML+CSS+JS w jednym pliku, osadzony przez `include_str!`). |
| [`src/ui.rs`](src/ui.rs) | `ui_core1` (Core 1, ~49 FPS) | Pętla renderowania, fonty, motyw, kafelki, wspólne prymitywy rysujące. |
| [`src/designs/`](src/designs/README.md) | `ui_core1` | Układy ekranu (jeden plik = jeden design). |
| [`tools/gen_fonts.py`](tools/gen_fonts.py) | host | Generator fontów `.fnt` z TTF. |
| [`sdkconfig.defaults`](sdkconfig.defaults), [`partitions.csv`](partitions.csv) | build | Konfiguracja ESP-IDF i tablica partycji (NVS 64 KB, aplikacja ~3.9 MB). |

### 2. Przepływ danych

```
CAN / symulator ──► can.rs: decode_can_frame ──► DashState.set_param_value(idx, id, val)
                                                   │  (param_values[idx] + nazwane atomiki)
                                                   ▼
                                        DashState.snapshot() ──► ui.rs (ekran)
                                                              ├─► web.rs ws_bcast (telefon, co 150 ms)
                                                              ├─► ble.rs ble_core0 (telefon przez BLE, co 200 ms)
                                                              ├─► logger.rs (CSV)
                                                              └─► odometer.rs (przebieg)

Telefon (Wi-Fi: POST /api/config  |  BLE: {"op":"set_config"}) ──► api::apply_config ──► DashConfig::sanitize() ──► StorageManager::save_config (NVS)
                                   └─► *state.config = cfg; config_generation += 1
                                        └─► każdy wątek porównuje config_generation i przeładowuje swoją kopię
```

### 3. Złote zasady (łamanie ich psuje płytkę lub obraz)

1. **Core 1 należy wyłącznie do LCD i `ui_core1`.** Nowe wątki przypinaj do Core 0. Nie wywołuj blokujących operacji (NVS, Wi-Fi, mutexy trzymane długo, `sleep`) z pętli renderowania.
2. **Wymiana danych między wątkami tylko przez `DashState`:** atomiki (`AtomicF32`, `AtomicU32`, …) dla telemetrii, `RwLock<DashConfig>` + `config_generation` dla ustawień. Wątki czytają konfigurację raz i trzymają lokalną kopię (`cached_cfg`); nie bierz `config.read()` w każdej iteracji gorącej pętli.
3. **Każda zmiana konfiguracji = `sanitize()` + zapis do NVS + `config_generation.fetch_add(1)`.** Bez inkrementacji ekran i CAN nie zobaczą zmiany.
4. **Pętla UI: zero alokacji, mały stos (16 KB), zero trygonometrii na piksel.** Szczegóły w [`src/designs/README.md` → sekcja 4](src/designs/README.md#4-krytyczne-ograniczenia-sprzętowe-i-kompilatora).
5. **Bug Xtensa LLVM (`Cannot select PCREL_WRAPPER`):** funkcje ze stałymi `f32` oznaczaj `#[inline(never)]`. Pola `f32` w strukturach deserializowanych przez serde deserializuj przez `de_f32_via_f64` (patrz `state.rs`). Nie zmieniaj `opt-level = "s"` ani flagi `-vectorize-slp=false`.
6. **Flash ma ograniczoną liczbę zapisów.** Nie zapisuj do NVS cyklicznie; zapisuj po zdarzeniu (zmiana ustawień, przejechany km, zgaszenie silnika).
7. **Wsteczna kompatybilność konfiguracji:** w NVS leży JSON ze starszych wersji firmware. Nowe pola zawsze z `#[serde(default = ...)]`, nigdy nie zmieniaj nazwy ani typu istniejącego pola bez migracji (wzór: `DashConfig::migrate_legacy_theme`).
8. **Budżety pamięci:** duże bufory (> 512 B) na stercie (trafią do PSRAM), nie na stosie. Wewnętrzny SRAM jest zarezerwowany dla DMA LCD i Wi-Fi.

### 4. Przepisy: co zmienić przy typowych zadaniach

#### A. Nowy parametr CAN
- **Bez zmian w kodzie:** użytkownik może dodać własny parametr w panelu WWW (zakładka `CAN` → dodaj parametr). Jest on dekodowany, wyświetlany w kafelkach, logowany i wysyłany przez WebSocket automatycznie (`param_values[idx]`).
- **Jako parametr wbudowany (domyślny):**
  1. `state.rs` → `default_can_params_with_base()` — dodaj `CanParamDef` z `builtin: true` i unikalnym `id` (snake_case, ASCII).
  2. `web_index.html` → `DEFAULT_PARAMS` (ta sama definicja!) oraz `RUSEFI_OFFSETS`, jeśli ID ramki zależy od bazowego adresu.
  3. `state.rs` → `initial_value_for_id()` — sensowna wartość startowa (opcjonalnie).
  4. `ui.rs` → `classify_slot_bar()` — skala paska w kafelku (inaczej wybierana z jednostki).
  5. `can.rs` → `step_demo_simulator()` — realistyczna wartość w Demo Mode (inaczej generyczna sinusoida).
  6. Tylko jeśli logika firmware musi znać tę wartość z nazwy (alarm, obliczenia): dodaj nazwany atomik w `DashState`, jego obsługę w `set_param_value()` oraz pole w `TelemetrySnapshot` i `snapshot()`.
- Limit: `MAX_PARAMS = 32` łącznie (wbudowane + własne).

#### B. Nowe ustawienie w `DashConfig`
1. `state.rs`: dodaj pole z komentarzem `///` i `#[serde(default = "default_xxx")]` (+ `deserialize_with = "de_f32_via_f64"` dla `f32`), funkcję `default_xxx()`, wartość w `impl Default` i walidację/clamp w `sanitize()`.
2. `web_index.html`: odczyt w `applyConfigToForm(cfg)` **i** zapis w obiekcie `payload` w `saveConfig()` (dotyczy Wi-Fi i Bluetooth, to ten sam plik; po zmianie skopiuj go do `docs/index.html`). **Pułapka:** panel wysyła zawsze pełny obiekt konfiguracji. Pole, którego brakuje w `payload`, wraca do wartości domyślnej przy każdym zapisie z telefonu.
3. Konsument (np. `can.rs`, `ui.rs`, `logger.rs`) czyta wartość z lokalnej kopii odświeżanej po zmianie `config_generation`. W `ui.rs` rzeczy zależne od konfiguracji przelicz w `rebuild_caches()` / `resolve_slots()`, nie co klatkę.
4. Limit: serializowany JSON konfiguracji musi zmieścić się w **16 KB** (bufor w `POST /api/config` i w `StorageManager::load_config`). Jeśli to przekroczysz, zwiększ oba bufory naraz.

#### C. Nowy endpoint HTTP
1. `web.rs` → `start_wifi_and_web()`: dodaj `server.fn_handler(...)` wzorem istniejących (sklonuj `Arc`, czytaj body w pętli z limitem rozmiaru, odpowiadaj JSON-em).
2. `max_uri_handlers: 16`, a obecnie zarejestrowanych jest **12** (wliczając `/ws`). Po przekroczeniu limitu rejestracja kończy się błędem i Wi-Fi/WWW nie wystartuje. Zwiększ limit, jeśli potrzeba.
3. Ścieżki pod `/api/` są automatycznie pomijane przez Service Worker (bez cache).
4. Dopisz endpoint do komentarza `//!` na górze `web.rs`.
5. Logikę zmieniającą stan trzymaj w `api.rs` i dodaj odpowiadające `op` w `ble.rs` (`handle_request`) oraz mapowanie w `apiFetch()` w `web_index.html`, inaczej aplikacja Bluetooth nie będzie miała tej funkcji.

#### D. Nowe dane na żywo dla telefonu (WebSocket)
- Dodaj pole do `TelemetrySnapshot` i wypełnij je w `DashState::snapshot()` (`state.rs`). Struktura jest serializowana do JSON i wysyłana przez WebSocket co 150 ms (oraz przez BLE co 200 ms) oraz natychmiast przy zmianie stanu alarmu EGT. Obsłuż pole w handlerze `ws.onmessage` w `web_index.html`.
- `TelemetrySnapshot` używają też UI i logger. Trzymaj ją małą i bez alokacji (`Copy`).

#### E. Nowy wyzwalacz loggera
- `logger.rs` → `evaluate_trigger()`: nowa gałąź `match cfg.log_trigger_mode`.
- `web_index.html` → `<select id="log-trigger-mode">` oraz `onLogTriggerModeChange()`.
- Zaktualizuj komentarz pola `log_trigger_mode` w `state.rs`.

#### F. Nowa wartość w NVS
- Cały dostęp do NVS idzie przez `StorageManager` w `odometer.rs` (namespace `uadash_rs`). Dodaj stałą `KEY_*` (**max 15 znaków**, limit NVS) oraz metody `load_*` / `save_*`.
- Partycja NVS ma 64 KB. Duże bloby (np. log 12 KB) usuwaj przed zapisem nowego, jak robi `save_last_log`.

#### G. Nowy wątek / zadanie w tle
- `main.rs`: `ThreadSpawnConfiguration { pin_to_core: Some(Core::Core0), .. }.set()` działa dla **wszystkich kolejnych** `std::thread::spawn`, więc nowe wątki dodawaj po bloku Core 0 (CAN). Ustaw rozsądny `stack_size` (6–8 KB) i nadaj nazwę.
- Wątek dostaje `Arc<DashState>` (i ewentualnie `Arc<StorageManager>`). Pętla musi mieć `sleep`, inaczej zagłodzi watchdog Core 0.

#### H. Nowy design ekranu / font / element rysowany
- Pełna checklista: [`src/designs/README.md`](src/designs/README.md) (rejestr w `designs/mod.rs`, karty w `web_index.html`, fonty przez `tools/gen_fonts.py`).
- Wspólne prymitywy rysujące dodawaj do `ui.rs` jako `pub(crate)`, z warunkiem przerysowania `if full || st.x != f.x` (podwójne buforowanie).

#### I. Sprzęt / piny / ESP-IDF
- Piny i inicjalizacja peryferiów: `board.rs` (stałe `PIN_*`). `GPIO19`/`GPIO20` są zajęte przez CAN (natywny USB nie działa).
- Opcje ESP-IDF zmieniaj w `sdkconfig.defaults`. Po zmianie zrób czysty build (`cargo clean` lub usuń `C:/t`), inaczej stary `sdkconfig` zostanie w cache.

### 5. Weryfikacja przed zakończeniem pracy

Projekt **nie ma testów jednostkowych** (kod zależy od ESP-IDF i kompiluje się tylko na target Xtensa). Minimum:

1. `cargo check --release`, a potem `cargo build --release`. Oba muszą przejść bez błędów. Ostrzeżenia, które dodałeś, popraw.
2. Jeśli płytka jest podłączona: wgraj firmware i sprawdź log startowy (`=== Booting uDash-RS ...`, `UI rendering loop started on Core 1`, `Wi-Fi SoftAP 'uDash-S3' started!`). Procedura w [`src/designs/README.md` → sekcja 5](src/designs/README.md#5-budowanie-wgrywanie-i-uruchamianie-na-płytce-waveshare-esp32-s3-touch-lcd-7).
3. Przetestuj funkcję w **Demo Mode** (bez magistrali CAN) oraz przez panel `http://192.168.71.1`: zapis ustawień, odświeżenie strony (czy wartość się utrzymała), restart płytki (czy przetrwała w NVS).
4. Gdy nie da się zbudować ani wgrać (brak toolchaina, sandbox), napisz to wprost w podsumowaniu, zamiast deklarować, że działa.

### 6. Utrzymanie dokumentacji

Po dodaniu funkcji zaktualizuj:
- ten plik (sekcja „Główne cechy” i/lub przepisy powyżej, jeśli zmienił się sposób rozszerzania),
- komentarz `//!` na górze zmienionego modułu (np. lista endpointów w `web.rs`, mapa ramek w `can.rs`),
- [`src/designs/README.md`](src/designs/README.md) przy zmianach w designach lub API renderera.
