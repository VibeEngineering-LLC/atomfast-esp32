# Provenance of published facts / Происхождение опубликованных сведений

The description of the BLE protocol (UUIDs and the layout of the 13-byte notification) was obtained by analysing the
source code of the manufacturer's Android application ([`Am6er/atomswift`](https://github.com/Am6er/atomswift), a private
repository), with the permission of its author. The same source gave the Java fragment quoted in
`references/atomfast-onair-protocol.md`. The table below states where each listed fact comes from and whether it was
confirmed on the author's own device; it makes no statement about other information in the repository.
Описание BLE-протокола (UUID и разметка 13-байтового уведомления) получено разбором исходников Android-приложения
изготовителя ([`Am6er/atomswift`](https://github.com/Am6er/atomswift), приватный репозиторий) с разрешения его автора.
Оттуда же взят Java-фрагмент, приведённый в `references/atomfast-onair-protocol.md`. В таблице ниже указано, откуда
взят каждый перечисленный факт и подтверждён ли он на собственном приборе; об остальных сведениях репозитория журнал
ничего не утверждает.

## Methods / Способы

| Code | Method / Способ |
|---|---|
| SRC | Analysis of the source code of the manufacturer's application, with its author's permission / разбор исходников приложения изготовителя с разрешения его автора |
| PROBE | Connection of the project's own firmware to the author's own device; where stated, compared with the app screen / подключение собственной прошивки к своему прибору; где указано — сверка с экраном приложения |
| OWN | Own experiment or measurement / собственный эксперимент или измерение |

## Log / Журнал

| Fact / Факт | Where / Где | Method | Source / Источник | Date | Verified |
|---|---|---|---|---|---|
| UUID сервиса и характеристик | `references/atomfast-onair-protocol.md:14-28` | SRC | `GattAttributes.java` из `Am6er/atomswift` | 2026-06 | на приборе — только сервис и характеристика измерений |
| Разметка 13-байтового уведомления и Java-фрагмент разбора | `references/atomfast-onair-protocol.md:46-87` | SRC | `AtomDeviceNRF.java` из `Am6er/atomswift` | 2026-06 | см. следующую строку |
| Значение `retry_delay = 600` | `README.md:394` | SRC | приложение AtomSwift | — | no |
| Уведомление 13 байт: флаги; доза и мощность дозы float32 LE; импульсы за 2 с uint16 LE; заряд int8; температура int8 | `references/atomfast-onair-protocol.md:46-87` | PROBE | AtomFast Plus2 и ESP32; пример кадра; одно сравнение с экраном приложения (длинное сравнение по всем величинам не проводилось, `README.md:106`) | 2026-06-12 | yes |
| Уведомления приходят раз в 2 с | `references/atomfast-onair-protocol.md:38` | PROBE | свой прибор | 2026-06-12 | yes |
| MTU 23; сопряжение не требуется; одно подключение одновременно | `README.md:321-327` | PROBE | свой прибор и плата ESP32 | 2026-06 | yes |
| По 156 784 записям байт флагов всегда 0 | `references/atomfast-onair-protocol.md:54` | OWN | накопленные записи со своего прибора | — | yes |
