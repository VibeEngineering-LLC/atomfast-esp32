# Third-party notices / Сторонние компоненты

Условия ниже относятся к сторонним частям конфигураций и бинарных прошивок из релизов. Собственный код проекта — по `LICENSE`.
The terms below apply to third-party parts of the configurations and of the binary firmware in releases. The project's own code is covered by `LICENSE`.

Состав прошивок не сверялся по map-файлам; версии, не названные ниже, в текстах релизов не записаны.
The firmware composition has not been checked against link maps; versions not named below are not recorded in the release notes.

## AtomFast F1 W38 · Espressif ESP32-S3-DevKitC-1-N32R16V v1.1

`atomfast-f1-w38.factory.bin` — собственная сборка проекта для ESP32-S3. Включает загрузчик, таблицу разделов, начальные записи выбора приложения и подписанное приложение. Авторский код проекта распространяется по [MIT](LICENSE).

Сборка использует ESP-IDF 5.5.7 и esp-idf-sys 0.37.2. См. [Apache-2.0](LICENSES/Apache-2.0.txt) и [лицензии компонентов ESP-IDF](LICENSES/ESP-IDF-components.md). Для Rust и библиотек serde, serde_json, sha2 действуют условия MIT или Apache-2.0. Сведения о зависимостях находятся в [Cargo.lock](rust/Cargo.lock). Веб-интерфейс использует js-sha256 0.11.1, Copyright (c) 2014–2025 Chen, Yi-Cyuan. [Уведомление MIT](rust/web/f1/sha256.js) включено в код библиотеки.

## esphome/bluetooth-proxies — Apache-2.0

Конфигурации `firmware/esp32-s3-devkitc/atomfast_gateway_s3.yaml` и `firmware/esp32-classic/atomfast_gateway.yaml` построены на `esp32-generic/esp32-generic.yaml` из https://github.com/esphome/bluetooth-proxies и изменены (изменения описаны в заголовках файлов и в `firmware/CHANGELOG.md`).
The configurations are based on `esp32-generic/esp32-generic.yaml` from that repository and have been modified (changes are described in the file headers and in `firmware/CHANGELOG.md`).

Text: [`LICENSES/Apache-2.0.txt`](LICENSES/Apache-2.0.txt).

## Прошивка ESPHome: релиз `v0.9.2-s3` / ESPHome firmware

- **ESPHome** — Copyright (c) 2019 ESPHome. C++/runtime — GPL-3.0, Python — MIT. Бинарные прошивки этого релиза распространяются на условиях GPL-3.0 / these binaries are distributed under GPL-3.0. Text: [`LICENSES/GPL-3.0.txt`](LICENSES/GPL-3.0.txt).
  Соответствующие исходные тексты / corresponding source: этот репозиторий по тегу релиза и https://github.com/esphome/esphome (версия ESPHome в тексте релиза не записана).
- **ArduinoJson** — MIT, Copyright (c) Benoit Blanchon. Text: [MIT](#mit).
- **ESP-IDF** — см. ниже / see below.

## Прошивки ESP-IDF: релизы `v0.1.0-e16g`–`v0.1.0-e16k` / ESP-IDF firmware

- **ESP-IDF 5.4** — Apache-2.0, Espressif Systems (Shanghai) CO LTD. https://github.com/espressif/esp-idf
- **Компоненты из реестра** (mDNS, LittleFS и другие): **espressif/mdns** — Apache-2.0; **joltwallet/littlefs** (esp_littlefs, MIT) и **littlefs** (BSD-3-Clause); **cJSON** — MIT.

## ESP-IDF и компоненты в составе прошивок / ESP-IDF and bundled components

FreeRTOS (MIT), lwIP (BSD-3-Clause), Mbed TLS (Apache-2.0), wpa_supplicant (BSD-3-Clause), библиотеки Wi-Fi, PHY и Bluetooth от Espressif (Apache-2.0), стек Bluetooth Bluedroid (Apache-2.0), newlib (лицензии типа BSD) и другие.
Тексты / texts: [`LICENSES/ESP-IDF-components.md`](LICENSES/ESP-IDF-components.md), [`LICENSES/Apache-2.0.txt`](LICENSES/Apache-2.0.txt).

<a id="mit"></a>
## MIT License

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
