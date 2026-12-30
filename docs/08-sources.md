# Первичные материалы M1

Espressif ESP32-S3-DevKitC-1 v1.1 User Guide, Hardware Reference, Power Supply Options, Ordering Information
https://docs.espressif.com/projects/esp-dev-kits/en/latest/esp32s3/esp32-s3-devkitc-1/user_guide_v1.1.html#power-supply-options
Варианты входа USB, 5V/GND, 3V3/GND. Схема v1.1, лист 2, USB-to-UART и LDO
https://dl.espressif.com/dl/schematics/SCH_ESP32-S3-DevKitC-1_V1.1_20221130.pdf
ESP32-S3-WROOM-2 Datasheet, таблица 6-2. VDD33 3,0 / 3,3 / 3,6 В, ток источника модуля от 0,5 А.
https://documentation.espressif.com/esp32-s3-wroom-2_datasheet_en.pdf#page=27

https://github.com/Am6er/AtomFast-KBRadar-py/blob/9bdb3dff276e6f1db605e7bf5c34f4b7aaa8f0fe/AtomFast-KBRadar-Win.py#L85-L90
Строки 8, 42, 85–90. Характеристика соответствует CHARACTERISTIC в [декодере](../rust/core/src/decoder.rs). Поля data[1:5], data[5:9], data[11], data[12]. Масштаб вывода 100.

С1 488cd6235484886ad5a0b9675f82e1c03bb23bd2 main/af_parse.h 26–54 и main/ble_gw.c 85, 90, 717

## ESP-IDF v5.5.7

SHA-256 архива esp-idf-v5.5.7-official.zip — 78d691644a0033ccf36e4e4e5efd59466afe5a5a91af6435939d72654b2d6709.

- [components/bootloader/Kconfig.projbuild, строки 509–550](https://github.com/espressif/esp-idf/blob/v5.5.7/components/bootloader/Kconfig.projbuild#L509-L550)
- [components/bootloader/Kconfig.projbuild, строки 619–645](https://github.com/espressif/esp-idf/blob/v5.5.7/components/bootloader/Kconfig.projbuild#L619-L645)
- [components/soc/esp32s3/include/soc/soc_caps.h, строки 525–525](https://github.com/espressif/esp-idf/blob/v5.5.7/components/soc/esp32s3/include/soc/soc_caps.h#L525-L525)
- [components/esp_rom/esp32s3/include/esp32s3/rom/secure_boot.h, строки 41–47](https://github.com/espressif/esp-idf/blob/v5.5.7/components/esp_rom/esp32s3/include/esp32s3/rom/secure_boot.h#L41-L47)
- [components/bootloader_support/src/bootloader_utility.c, строки 470–483](https://github.com/espressif/esp-idf/blob/v5.5.7/components/bootloader_support/src/bootloader_utility.c#L470-L483)
- [components/bootloader_support/src/bootloader_utility.c, строки 576–619](https://github.com/espressif/esp-idf/blob/v5.5.7/components/bootloader_support/src/bootloader_utility.c#L576-L619)
