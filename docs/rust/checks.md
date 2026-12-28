# AF-08 · Карта проверок

Рабочий документ. Каждая строка связывает условие [ТЗ](requirements.md) с проектным решением и отдельным контрольным примером. Полная процедура доступна по последней ссылке в строке. Сроки и ответственность остаются по §8 ТЗ. Ни одна строка сама по себе не означает прохождения испытания.

| Требование | Решение | Контрольный пример | Проверка |
|---|---|---|---|
| [БЛ-01](requirements.md#req-ble-01) Выбор и повторное подключение дозиметра | [Проект §1](design.md) | Старый сеанс после нового выбора не меняет ряд | [А](requirements.md#test-ble-01) |
| [БЛ-02](requirements.md#req-ble-02) Состав и проверка сообщения AtomFast | [Проект §1](design.md) | Длины 12, 13 и 14. Обычная регистрация только для 13 | [А](requirements.md#test-ble-02) |
| [БЛ-03](requirements.md#req-ble-03) Отсутствие прибора и действительный ноль | [Проект §1](design.md) | Нулевой пакет даёт две секунды, отсутствие пакета даёт разрыв | [А](requirements.md#test-ble-03) |
| [ДТ-02](requirements.md#req-sensor-02) Явное включение каждого датчика | [Проект §2](design.md) | После обнаружения список виден, записей до включения нет | [А](requirements.md#test-sensor-02) |
| [ДТ-03](requirements.md#req-sensor-03) Отключение и временный отказ | [Проект §2](design.md) | Отключение при активном опросе оставляет историю без нового отсчёта | [А](requirements.md#test-sensor-03) |
| [ДТ-04](requirements.md#req-sensor-04) Исходные значения, поправки и единицы | [Проект §2](design.md) | Проверить равенство пределу и превышение на единицу без округления | [А](requirements.md#test-sensor-04) |
| [ВР-01](requirements.md#req-clock-01) Выбор и установка источника времени | [Проект §2](design.md) | Неисправные часы не подставляют дату сообщения | [А](requirements.md#test-clock-01) |
| [ВР-02](requirements.md#req-clock-02) Регистрация без календарного времени | [Проект §2](design.md) | Привязка в другом запуске не датирует предыдущий | [А](requirements.md#test-clock-02) |
| [И-01](requirements.md#req-ui-01) Страницы и навигация | [Проект §3](design.md) | На каждой странице после отказа остаётся путь к исправлению | [А](requirements.md#test-ui-01) |
| [И-02](requirements.md#req-ui-02) История, графики и CSV | [Проект §3](design.md) | Диапазон на границе окна совпадает с экспортом той же детализации | [А](requirements.md#test-ui-02) |
| [И-03](requirements.md#req-ui-03) Разовые и серийные замеры | [Проект §1](design.md) | Пауза и неудачная попытка не удваивают результат | [А](requirements.md#test-ui-03) |
| [И-04](requirements.md#req-ui-04) Настройки и обслуживание | [Проект §3](design.md) | Вторая вкладка со старой редакцией получает конфликт | [А](requirements.md#test-ui-04) |
| [И-05](requirements.md#req-ui-05) Отображение состояния доставки | [Проект §4](design.md) | CSV и экран имеют один номер снимка и одинаковые количества | [А](requirements.md#test-ui-05) |
| [И-08](requirements.md#req-ui-08) Диагностика дополнительных функций | [Проект §3](design.md) | Отказ брокера виден отдельно от отказа приёма | [А](requirements.md#test-ui-08) |
| [ХР-01](requirements.md#req-hr-01) Виды записей | [Хранение](storage.md) | Перебрать 32 режима, пропуск и смену источника | [А](requirements.md#test-hr-01) |
| [ХР-02](requirements.md#req-hr-02) Гибкие квоты встроенной памяти | [Хранение](storage.md) | Проверить один, два и три буфера при возврате занятой квоты | [А](requirements.md#test-hr-02) |
| [ХР-03](requirements.md#req-hr-03) Вместимость microSD и срок хранения | [Хранение](storage.md) | Сохранить 69 суток без вытеснения на контрольной карте | [А](requirements.md#test-hr-03) |
| [ХР-04](requirements.md#req-hr-04) Перенос с проверкой целостности | [Хранение](storage.md) | Оборвать копирование перед переключением и после него | [А](requirements.md#test-hr-04) |
| [ХР-05](requirements.md#req-hr-05) Внутренняя резервная копия | [Хранение](storage.md) | При удалении карты проверить состав оставшегося внутреннего резерва | [А](requirements.md#test-hr-05) |
| [ХР-06](requirements.md#req-hr-06) Вытеснение при нехватке места и учёт потерь | [Хранение](storage.md) | Двойная копия не считается двумя потерями | [А](requirements.md#test-hr-06) |
| [ХР-07](requirements.md#req-hr-07) Отказ или замена карты | [Хранение](storage.md) | Ответ прежней карты не завершает перенос на новую | [А](requirements.md#test-hr-07) |
| [ХР-08](requirements.md#req-hr-08) История отключённого буфера и явная очистка | [Хранение](storage.md) | Выключение источника не удаляет ранее записанное | [А](requirements.md#test-hr-08) |
| [ХР-09](requirements.md#req-hr-09) Расчёт ёмкости microSD и глубины хранения | [Хранение](storage.md) | Для последнего полного дня хватает байтов, для следующего уже нет | [А](requirements.md#test-hr-09) |
| [И-07](requirements.md#req-ui-07) Wi-Fi и настройка сети | [Проект §3](design.md) | Смена сети сохраняет выбранный прибор и очередь | [А](requirements.md#test-ui-07) |
| [И-06](requirements.md#req-ui-06) MQTT, Home Assistant и внешние получатели | [Проект §3](design.md) | Ответ внешнего приёмника не продвигает очередь основной БД | [А](requirements.md#test-ui-06) |
| [ОБ-01](requirements.md#req-fw-01) Обновление по Wi-Fi из файла и с GitHub | [Проект §5](design.md) | При прерывании загрузки остаётся прежняя версия | [А](requirements.md#test-fw-01) |
| [ОБ-04](requirements.md#req-fw-04) Границы сброса и очистки | [Проект §5](design.md) | Сброс сети не очищает историю и ключи регистрации | [А](requirements.md#test-fw-04) |
| [С-03](requirements.md#req-c-03) Защита настроек и данных при ошибке чтения | [Проект §5](design.md) | Ошибка чтения исключает автоматическое стирание | [А](requirements.md#test-c-03) |
| [ДТ-05](requirements.md#req-sensor-05) Изоляция отказов и возобновление опроса | [Проект §2](design.md) | Отказ одной группы не блокирует другую | [А](requirements.md#test-sensor-05) |
| [ПТ-03](requirements.md#req-power-03) Допустимые потери при смене источника питания | [Питание, О-3](requirements.md#o-3) | Две утраты при одном переходе означают отказ | [А](requirements.md#test-power-03) |
| [ПТ-04](requirements.md#req-power-04) Завершение работы и возвращение питания | [Питание, О-3](requirements.md#o-3) | Возврат питания при остановке не запускает два писателя | [А](requirements.md#test-power-04) |
| [ОБ-02](requirements.md#req-fw-02) Возврат к рабочей версии | [Проект §5](design.md) | Неподтверждённый запуск возвращает прежний образ с очередью | [А](requirements.md#test-fw-02) |
| [ОБ-03](requirements.md#req-fw-03) Восстановление без перезагрузки и крайние меры | [Проект §5](design.md) | Отказ одного узла не вызывает общий перезапуск | [А](requirements.md#test-fw-03) |
| [ПТ-02](requirements.md#req-power-02) Запрет заряда до подтверждения условий | [Питание, О-3](requirements.md#o-3) | При недостоверной температуре аппаратный запрет сохраняется | [А](requirements.md#test-power-02) |
| [ДТ-01](requirements.md#req-sensor-01) Места установки и различимость каналов | [Проект §2](design.md) | Два одинаковых датчика различимы после смены порядка опроса | [А](requirements.md#test-sensor-01) |
| [ПТ-01](requirements.md#req-power-01) Состав оборудования и контроль питания | [Питание, О-3](requirements.md#o-3) | Без контроллера нет вымышленных показаний аккумулятора | [А](requirements.md#test-power-01) |
| [С-01](requirements.md#req-c-01) Состав версий на C | [Проект §3](design.md) | Сопоставить отдельно обе версии и сохранить различия | [А](requirements.md#test-c-01) |
| [С-02](requirements.md#req-c-02) Проверка правильности независимо от совпадения с C | [Проект §1](design.md) | Сравнить с расчётом независимо от совпадения с C | [А](requirements.md#test-c-02) |
| [БД-01](requirements.md#req-db-01) Принадлежность ряда и непрерывность нумерации | [Проект §4](design.md) | Два экземпляра с одинаковым номером дают две позиции | [А](requirements.md#test-db-01) |
| [БД-02](requirements.md#req-db-02) Идентичность при изменении времени | [Проект §4](design.md) | Уточнение через границу раздела сохраняет одно измерение | [А](requirements.md#test-db-02) |
| [БД-12](requirements.md#req-db-12) Импорт и доступ внешних клиентов | [Проект §3](design.md) | Переименование файла не удваивает историю | [А](requirements.md#test-db-12) |
| [БД-03](requirements.md#req-db-03) Первая привязка к базе | [Проект §4](design.md) | Непустая совместимая цель подключается автоматически | [А](requirements.md#test-db-03) |
| [БД-04](requirements.md#req-db-04) Конфликт привязки и смена получателя | [Проект §4](design.md) | Смена цели не переносит прежний статус доставки | [А](requirements.md#test-db-04) |
| [БД-05](requirements.md#req-db-05) Разрыв связи и ручная отправка | [Хранение](storage.md) | Команда прерывает ожидание, сохраняет значение периода | [А](requirements.md#test-db-05) |
| [БД-06](requirements.md#req-db-06) Повторная доставка и конфликт содержимого | [Проект §4](design.md) | Два одновременных повтора создают одну версию | [А](requirements.md#test-db-06) |
| [БД-07](requirements.md#req-db-07) Условия окончательного подтверждения | [Проект §4](design.md) | Фиксация без свидетельства оставляет очередь | [А](requirements.md#test-db-07) |
| [БД-08](requirements.md#req-db-08) Версии и запоздалые ответы | [Проект §4](design.md) | Старый ответ после уточнения не закрывает новую версию | [А](requirements.md#test-db-08) |
| [БД-15](requirements.md#req-db-15) Отказ одной записи или всего получателя | [Проект §4](design.md) | Неисправная строка не задерживает исправные | [А](requirements.md#test-db-15) |
| [БД-09](requirements.md#req-db-09) Сверка после отката базы | [Проект §4](design.md) | Проверять откат с неизменным максимальным номером | [А](requirements.md#test-db-09) |
| [БД-10](requirements.md#req-db-10) Границы полноты и пропуски | [Проект §4](design.md) | Пропуск внутри ряда и отсутствие конца различаются | [А](requirements.md#test-db-10) |
| [БД-11](requirements.md#req-db-11) Классификация потерь и перерывов | [Проект §4](design.md) | Поздняя находка исправляет потерю и сохраняет прошлый отчёт | [А](requirements.md#test-db-11) |
| [БД-13](requirements.md#req-db-13) Независимый журнал подтверждений | [Проект §4](design.md) | Утрата журнала требует явного решения о его восстановлении | [А](requirements.md#test-db-13) |
| [БД-14](requirements.md#req-db-14) Регистрация восстановления и новое поколение базы | [Проект §4](design.md) | После восстановления не принимать старый допуск | [А](requirements.md#test-db-14) |
| [ОБ-05](requirements.md#req-fw-05) Полномочия и конфиденциальность | [Проект §3](design.md) | Изменение без права отклонено, секрет не попадает в выгрузку | [А](requirements.md#test-fw-05) |

## Границы доказательств

Для ПТ-01…04 указан раздел условий. Электрическая схема и измерения полного комплекта пока не подтверждены. Для БЛ-02 синтетические кадры дополняют, но не заменяют сообщения реального прибора с установленной версией. Для С-01 и С-02 исходники и стендовый образ требуют раздельной идентификации. Для БД-13 и БД-14 изоляцию реестра и журнала проверяют на фактической площадке восстановления.

## Совместимость запросов

Перечень получен из регистраций двух версий C. Приведены пользовательские пути без условной диагностики. Пять действий замеров учтены отдельно. Проверять запрос, ответ, тип содержимого, действие и повтор при потере ответа в каждом применимом состоянии. Изменяющие действия моделировать на изолированной копии. Факт регистрации пути не доказывает его доступности в конкретном режиме.

| Метод и путь | С1 | С2 |
|---|---|---|
| `GET /` | да | да |
| `GET /api/ble` | да | да |
| `GET /api/ble/cands` | да | да |
| `GET /api/ble/sessions` | да | да |
| `GET /api/ble/sessions.csv` | да | да |
| `GET /api/csrf-token` | да | да |
| `GET /api/debug/log` | да | да |
| `GET /api/debug/log/config` | да | да |
| `GET /api/debug/log/meta` | да | да |
| `GET /api/history.csv` | да | да |
| `GET /api/history/status` | да | да |
| `GET /api/log` | да | да |
| `GET /api/log.txt` | да | да |
| `GET /api/meas` | да | да |
| `GET /api/meas/journal` | да | да |
| `GET /api/meas/results` | да | да |
| `GET /api/meas/results.csv` | да | да |
| `GET /api/mqtt` | да | да |
| `GET /api/ota/challenge` | да | да |
| `GET /api/ota/github/channel` | да | да |
| `GET /api/ota/github/check` | да | да |
| `GET /api/ota/github/progress` | да | да |
| `GET /api/pg/config` | да | да |
| `GET /api/pg/status` | да | да |
| `GET /api/push` | да | да |
| `GET /api/sensors` | да | да |
| `GET /api/settings` | да | да |
| `GET /api/status` | да | да |
| `GET /api/system` | да | да |
| `GET /captive` | да | да |
| `GET /common-time.js` | да | да |
| `GET /connecttest.txt` | да | да |
| `GET /gen_204` | да | да |
| `GET /generate_204` | да | да |
| `GET /healthcheck` | да | да |
| `GET /history` | да | да |
| `GET /hotspot-detect.html` | да | да |
| `GET /library/test/success.html` | да | да |
| `GET /measure` | да | да |
| `GET /ncsi.txt` | да | да |
| `GET /readings` | да | да |
| `GET /series` | да | да |
| `GET /settings` | да | да |
| `GET /system` | да | да |
| `POST /api/ap-pass` | да | да |
| `POST /api/ap-pass/show` | да | да |
| `POST /api/ble-reconnect` | да | да |
| `POST /api/ble/cancel` | да | да |
| `POST /api/ble/forget` | да | да |
| `POST /api/ble/manual` | да | да |
| `POST /api/ble/rescan` | да | да |
| `POST /api/ble/select` | да | да |
| `POST /api/debug/log/config` | да | да |
| `POST /api/debug/log/flush` | да | да |
| `POST /api/fs/format` | нет | да |
| `POST /api/history/clear` | да | да |
| `POST /api/log/clear` | да | да |
| `POST /api/meas/delete` | да | да |
| `POST /api/meas/pause` | да | да |
| `POST /api/meas/resume` | да | да |
| `POST /api/meas/start` | да | да |
| `POST /api/meas/stop` | да | да |
| `POST /api/mqtt` | да | да |
| `POST /api/net-mode` | да | да |
| `POST /api/ota` | да | да |
| `POST /api/ota/github/channel` | да | да |
| `POST /api/ota/github/install` | да | да |
| `POST /api/ota/key` | да | да |
| `POST /api/pg/config` | да | да |
| `POST /api/pg/flush` | да | да |
| `POST /api/pg/test` | да | да |
| `POST /api/push` | да | да |
| `POST /api/push/reset` | да | да |
| `POST /api/push/test` | да | да |
| `POST /api/reboot-esp` | да | да |
| `POST /api/sensors` | да | да |
| `POST /api/sensors/model` | да | да |
| `POST /api/settings` | да | да |
| `POST /api/time` | да | да |
| `POST /api/wifi/reset` | да | да |
