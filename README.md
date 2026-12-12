# iCue Sync Connector

**iCue Sync Connector** (v1.2.10) synchronisiert RGB-Beleuchtung live von **Corsair iCUE 5** (über das offizielle iCUE SDK v4 — inkl. Murals, Lighting Link und Profil-Effekten) auf:

- **G.SKILL Trident Z5 DDR5 RAM** (und kompatible ENE DRAM RGB-Module über `ENE_DRAM_RGB_AIO` / `AacHal_x64.dll` COM HAL)
- **MSI GeForce RTX 40/50 GPUs** (über `nvapi64.dll` I2C direkt mit dem Onboard-ITE `IT8232`-Controller an Adresse `0x68` — **komplett ohne MSI Center / Mystic Light**)

Ohne Umgehung von iCUE-Signaturprüfungen, ohne Konsolenfenster im Hintergrund, mit eigenem App-Icon und standalone Windows-Installer.

---

## Features

- **Offizielle iCUE-SDK-v4-Anbindung (`iCUESDK.x64_2019.dll`)**: Liest berechnete Farben direkt per `CorsairGetLedColors`, ohne iCUE die Steuerung über Lüfter, Kühler oder Hubs zu entziehen.
- **Standalone für RAM & GPU**:
  - **RAM**: Steuert `ENE_RGB_AURA` direkt über die registrierte ENE-HAL-COM-Schnittstelle an — inklusive **Regenbogen-Laufleiste (`rainbow-bar`)**: Läuft automatisch per Quarz-Takt (`20 / 24 / 32 / 40 / 50 FPS` wählbar, `DIMMs synchron`) bzw. ENE-Hardware-Rainbow (mit optionalem **Auto-Resync**), schaltet im **Vollbild-/Game-Modus** automatisch auf 0-%-CPU-Hardware-Rainbow um und wechselt bei anderen iCUE-Profilen selbstständig auf Live-Sync zurück. Zudem pausiert der Sync automatisch bei ausgeschaltetem Display oder Windows-Sperrbildschirm und läuft im Windows-Effizienzmodus (`EcoQoS`).
  - **MSI GPU**: Spricht direkt über NVIDIA NVAPI I2C mit dem `IT8232`-Chip (keine `MSI_Center`- oder `LEDKeeper2.exe`-Dienste nötig).
- **Flüssiger Auto-Hardware-Rainbow auf MSI GPUs**:
  - Erkennt automatisch laufende iCUE-Regenbogen-Zyklen (`gpu_mode = "auto"`) und schaltet die GPU einmalig in ihren nativen Hardware-Effekt (`MODE_RAINBOW = 0x08`) um — absolut ruckelfrei ohne I2C-Bus-Drosselung.
  - Bei statischen Farben oder nicht-zyklischen Effekten schaltet der Connector automatisch auf **Live-Static-Sync** zurück (kein `MODE_IDLE`-Flackern, Rate-Limitierung per `gpu_fps`).
- **LEDs aus bei deaktiviertem Sync (`off_when_disabled = true`)**:
  - Pausierter Sync, einzeln deaktivierte Ziele (RAM/GPU), getrennte iCUE-Verbindung oder Beenden der App schalten die betroffenen LEDs sauber aus.
  - Einmalige Option im GPU-Menü: **`Standard (Flash): Aus speichern`** (schreibt `REG_SAVE = 0x3F` nur bei expliziter Nutzeraktion).
- **System-Tray & Autostart (`icue-sync-connector-tray.exe`)**:
  - Eigenes Multi-Resolution-App-Icon in Tray, Explorer, Startmenü und Apps & Features.
  - Strukturiertes, gruppiertes Kontextmenü:
    - **Sync pausieren / fortsetzen**
    - **Quellgerät (iCUE)** & **Helligkeit**
    - **RAM (Trident Z5)** *(Sync aktiv + DIMMs synchron (gleiches Muster) + DIMMs jetzt synchronisieren + Mapping-Modus Gradient / Durchschnitt / Mirror / Regenbogen-Laufleiste + Laufleisten-FPS 20 / 24 / 32 / 40 / 50 + Hardware Auto-Resync)*
    - **GPU (MSI RTX)** *(Sync aktiv + Modus + Effekt-Tempo + Live-Rate (Hz) + Standard (Flash): Aus speichern)*
    - **Einstellungen** *(Mit Windows starten (Autostart) + Bei deaktiviertem Sync: LEDs aus + Game-Modus: Hardware-Rainbow im Vollbild)*

---

## Installation (Windows x64)

### Option 1: Standalone-Installer (empfohlen)
1. Lade **`iCue-Sync-Connector-Setup.exe`** aus den [GitHub Releases](../../releases) herunter.
2. Starte `iCue-Sync-Connector-Setup.exe` (im Assistenten kannst du wählen, ob Autostart aktiviert werden soll; unbeaufsichtigt via `--silent` und optional `--no-autostart`).
3. Der Installer richtet `%LOCALAPPDATA%\iCue Sync Connector\`, optional den Windows-Autostart, Startmenü-Verknüpfungen und einen regulären Eintrag unter **Apps & Features** (inkl. Uninstaller) ein.

### Option 2: CLI-Installation & Autostart-Verwaltung
```powershell
.\icue-sync-connector.exe install
.\icue-sync-connector.exe install --no-autostart
.\icue-sync-connector.exe autostart on     # oder: off | status
.\icue-sync-connector.exe status
.\icue-sync-connector.exe uninstall
```

### Voraussetzungen
- **Corsair iCUE 5** mit aktiviertem SDK (Einstellungen → Software und Spiele / Integrations).
- Für **G.SKILL Trident Z5 DDR5 RAM**: `ENE_DRAM_RGB_AIO` (`AacHal_x64.dll`, wird u. a. mit G.SKILL Trident Z Lighting Control / ENE DRAM HAL installiert). Andere SMBus-RAM-Tools (z. B. G.SKILL `hid.exe`) im Autostart deaktivieren, um Bus-Konflikte zu vermeiden.
- Für **MSI RTX 40/50 GPUs**: Aktueller NVIDIA-Treiber (`nvapi64.dll`). MSI Center / Mystic Light wird **nicht** benötigt.

---

## CLI-Verwendung

```powershell
# Hardware, RAM-Capabilities, GPU-Chip-ID/FW und iCUE-Geräte prüfen
.\icue-sync-connector.exe probe --icue

# Statische Farbe oder Verlauf testen (--target all | ram | gpu)
.\icue-sync-connector.exe set "#00AAFF"
.\icue-sync-connector.exe set "#FF0055" --target gpu

# Manueller Konsolen-Sync (z. B. mit Regenbogen-Laufleiste auf RAM)
.\icue-sync-connector.exe sync --device "Commander" --mode rainbow-bar --fps 15 --gpu-mode auto --brightness 100
```

Konfiguration & Logs liegen unter:
- `%LOCALAPPDATA%\iCue Sync Connector\config.toml`
- `%LOCALAPPDATA%\iCue Sync Connector\connector.log`

---

## Selbst kompilieren & Installer bauen

Vorausgesetzt wird eine Windows-Rust-Toolchain (`x86_64-pc-windows-gnu`, `cargo`):

```powershell
# Tests, Release-Binaries, Icon-Embedding und iCue-Sync-Connector-Setup.exe bauen
.\scripts\build-installer.ps1
```

Der fertige Installer liegt anschließend unter `dist\iCue-Sync-Connector-Setup.exe`.

---

## Danksagung & Lizenzen

- Dieses Projekt steht unter der [MIT-Lizenz](LICENSE).
- Verwendet die offizielle Corsair **iCUE SDK v4** Redistribution (`sdk/iCUESDK.x64_2019.dll`).
- MSI GPU (`IT8232`) I2C-Registerdefinitionen basieren u. a. auf der Open-Source-Dokumentation des [OpenRGB](https://gitlab.com/CalcProgrammer1/OpenRGB)-Projekts (`MSIGPUv2Controller`).
