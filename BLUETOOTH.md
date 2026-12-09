# Aplikacja Bluetooth dla uDash-RS

Ta wersja firmware dodaje łączność **Bluetooth LE**, więc telefon nie musi już łączyć się z siecią Wi-Fi wyświetlacza i nie traci internetu.

## Co się zmieniło

| Obszar | Zmiana |
| :--- | :--- |
| Firmware | Nowy moduł `src/ble.rs` (NimBLE). Płytka rozgłasza się jako **uDash-S3** i obsługuje wszystko, co panel Wi-Fi: ustawienia, mapę CAN, przebieg, logi i dane na żywo. |
| Firmware | `src/api.rs`: wspólna logika zapisu dla Wi-Fi i Bluetooth. |
| Firmware | Progi ostrzeżeń dla każdego parametru (`warn_lo`, `warn_hi`). Kafelek na ekranie zmienia kolor na kolor alarmu, gdy wartość wyjdzie poza zakres. |
| Firmware | Nowe ustawienia: `wifi_enabled` (wyłączenie panelu Wi-Fi) i `ble_pin` (PIN parowania). |
| Aplikacja | `src/web_index.html` działa teraz w dwóch trybach: przez Wi-Fi (gdy otwarty z płytki, 192.168.71.1) albo przez Bluetooth (gdy otwarty z internetu). Kopia do hostowania: `docs/index.html`. |
| Aplikacja | Menu: **Wygląd**, **Adresy CAN**, **Ostrzeżenia**, **Logi**, **Pojazd**. |

Stare ustawienia zapisane w płytce wczytają się bez zmian (nowe pola mają wartości domyślne).

## 1. Wgranie firmware

Tak samo jak dotąd (patrz README):

```powershell
cargo run --release
```

Bez kompilowania możesz też wgrać gotowy plik z ZIP-a, `uDash-RS-bluetooth_app_0x20000.bin` (sama aplikacja, ustawienia i przebieg w pamięci zostają):

```powershell
espflash write-bin 0x20000 uDash-RS-bluetooth_app_0x20000.bin
```

Pierwsza kompilacja po zmianie potrwa dłużej, bo ESP-IDF przebuduje się z włączonym Bluetooth.
Po starcie w logu powinny pojawić się linie:

```
Wi-Fi SoftAP 'uDash-S3' started! ...
BLE: advertising as 'uDash-S3' (PIN pairing required)
```

## 2. Aplikacja na telefon: plik APK (zalecane)

Plik **`uDash.apk`** to zwykła aplikacja na Androida (6.0 i nowsze) z wbudowanym panelem i natywnym Bluetooth. Nie potrzebuje internetu ani GitHub Pages.

1. Skopiuj `uDash.apk` na telefon (kabel, Dysk Google, e-mail do siebie) i otwórz go.
2. Android zapyta o zgodę na instalowanie z tego źródła: zezwól (Ustawienia → Instalowanie nieznanych aplikacji). Play Protect może ostrzec, że aplikacja jest nieznana: wybierz „Zainstaluj mimo to”.
3. Uruchom **uDash** i zezwól na Bluetooth (i lokalizację na starszych Androidach).
4. Kliknij **Połącz z wyświetlaczem**, wybierz **uDash-S3** i wpisz PIN **123456**, gdy telefon o niego poprosi.

Kod aplikacji jest w folderze `android/`. Nowe APK buduje `android/build.sh` (Linux, pakiety Ubuntu: `aapt apksigner zipalign dalvik-exchange android-sdk-platform-23`).
Aktualizacje muszą być podpisane tym samym kluczem (`udash-release.jks`), inaczej Android nie zainstaluje ich na starą wersję.

## 2b. Alternatywa: aplikacja w przeglądarce (Android)

Web Bluetooth wymaga strony otwartej przez `https://`. Najprościej przez GitHub Pages:

1. Wrzuć projekt do repozytorium na GitHubie.
2. W repozytorium: **Settings → Pages → Build and deployment → Source: Deploy from a branch**, gałąź `main`, folder **`/docs`**.
3. Po minucie aplikacja będzie pod adresem `https://<twoj-login>.github.io/<nazwa-repo>/`.
4. Otwórz ten adres w **Chrome na Androidzie** i dodaj do ekranu głównego (menu ⋮ → „Dodaj do ekranu głównego”).

Połączenie:

1. Włącz Bluetooth (i lokalizację, jeśli Android o nią prosi).
2. Kliknij **Połącz z wyświetlaczem (Bluetooth)** i wybierz **uDash-S3**.
3. Przy pierwszym połączeniu Android poprosi o PIN: domyślnie **123456**.
4. Po połączeniu aplikacja wczyta ustawienia z wyświetlacza. Zmiany zapisujesz przyciskiem **Zapisz ustawienia na ekranie**.

Przy kolejnych otwarciach Chrome może połączyć się sam. Jeśli nie, kliknij Połącz jeszcze raz.

## 3. Ustawienia łączności (zakładka Pojazd)

- **Wi-Fi włączone**: odznacz, jeśli korzystasz tylko z Bluetooth. Zwalnia to radio i pamięć.
- **PIN Bluetooth**: 6 cyfr, `0` wyłącza PIN (każdy w pobliżu mógłby wtedy zmieniać ustawienia).
- Obie zmiany działają po **ponownym uruchomieniu** wyświetlacza (przycisk w tej samej zakładce). Po zmianie PIN-u usuń parowanie z uDash-S3 w ustawieniach Bluetooth telefonu i połącz się od nowa.

Panel Wi-Fi nadal działa jak wcześniej (sieć `uDash-S3`, http://192.168.71.1) i ma te same menu.

## 4. Progi ostrzeżeń

Zakładka **Ostrzeżenia** → tabela „Progi ostrzeżeń parametrów”. Dla każdego parametru wpisz `Min` i/lub `Max`
(w jednostkach parametru, np. °C, kPa). Puste pole = brak ostrzeżenia. Kolumna „Teraz” pokazuje bieżącą wartość
i świeci na czerwono, gdy próg jest przekroczony. Na wyświetlaczu ostrzeżenie widać na kafelkach, które pokazują ten parametr.

## Co zostało sprawdzone

- Firmware kompiluje się bez błędów i ostrzeżeń (`cargo build --release`, ESP-IDF 5.2.2, toolchain esp 1.92).
- Aplikacja została przetestowana automatycznie w przeglądarce bez ekranu, z symulowaną płytką: łączenie, wczytanie
  ustawień, dane na żywo, progi ostrzeżeń, zapis, przebieg, pobieranie logów i ponowne łączenie po zerwaniu. Tryb Wi-Fi też działa.
- **Nie** było testu na prawdziwej płytce ani telefonie. Rzeczy do sprawdzenia po wgraniu:
  1. Czy ekran działa płynnie przy włączonym Wi-Fi i Bluetooth naraz (oba korzystają z tego samego radia i pamięci).
  2. Czy parowanie z PIN-em przebiega bez problemów na Twoim telefonie.
  3. Czy zapis ustawień przez Bluetooth trwa rozsądnie (spodziewane 1–2 s).

Jeśli coś nie działa, skopiuj log z monitora portu szeregowego (`espflash monitor`) i odeślij.

## Protokół (dla programisty)

Usługa `5504a993-9e8f-4002-8719-98fcd08ab1dd`, charakterystyki RX (zapis), TX (odpowiedzi), TELE (telemetria).
Każda wiadomość to JSON zakończony znakiem nowej linii. Pełny opis operacji jest w komentarzu na górze `src/ble.rs`.
