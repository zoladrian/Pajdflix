# Dobieranie źródeł na Windowsie — wyniki testów

Próby z 17–18 listopada 2026. Numer polityki pochodzi z pola `startup_policy_version` w logu. Czas startu liczymy od kliknięcia do `first_frame`. Przy nieudanej sesji tabela podaje czas do `session_failed`.

## Wyniki odtwarzania

- Starszy EXE dał punkt odniesienia dla Fight Club — 275 s do pierwszej klatki. [Przekazanie testów Windows](docs/WINDOWS-STARTUP-HANDOFF.md)
- Dwie ręczne próby „Lilja 4-ever” dały pierwszą klatkę po 20,1 s i 59,3 s. W drugiej próbie pierwsze źródło czekało około 50 s bez postępu, a kolejne potrzebowało około 8,9 s. Dostępność polskich napisów pozostała niepotwierdzona. [Protokół prób](../../Pajdflix-android/TEST-URUCHAMIANIA-WINDOWS.md)
- W polityce 7 „Psychoza” i „Kolonia” pokazały pierwszą klatkę na pierwszym źródle po 29,9 s i 28,3 s. W sesji „Psychozy” po obrazie odnotowano timeout napisów. Te czasy uzasadniają sprawdzanie postępu przed odrzuceniem źródła po 25 s.
- Użytkownik zgłosił przypadek, w którym karta pokazała brak źródeł, a „Spróbuj ponownie” doprowadziło do odtworzenia. Osobno w polityce 7 sesja `1301f46a` zapisała wyczerpanie budżetu w 47,575 s i pierwszą klatkę w 162,544 s od początku tej sesji. Log nie oznacza osobno chwili kliknięcia ponowienia, więc te czasy nie mierzą opóźnienia od kliknięcia ponowienia. W późniejszej serii widziano również przejściowy komunikat o braku źródeł, po którym lista sama się wypełniła.

### Pięć filmów w profilu Fast — polityka 9

| Film | Próby | Wynik | Początek identyfikatora sesji |
| --- | ---: | --- | --- |
| Fight Club | 4 | 78,329 s, brak pierwszej klatki | `255e7e05` |
| Psychoza | 4 | 103,456 s, brak pierwszej klatki | `fd2449ab` |
| Obcy | 4 | 102,337 s, brak pierwszej klatki | `67a1df38` |
| Kolonia | 3 | 77,171 s, brak pierwszej klatki | `adf80906` |
| Lśnienie | 4 | 102,308 s, brak pierwszej klatki | `5422d912` |

W 19 próbach zapisano 17 zdarzeń `video_start_timeout` i 2 zdarzenia `torrent_engine_timeout`. W Fight Club próby trwały kolejno około 25,1 s, 14,0 s, 14,0 s i 25,1 s. Odczyt statystyk silnika zaczął przekraczać czas podczas „Psychozy”, a problem pojawiał się dalej w tej samej serii. Brak statystyk ogranicza możliwość oceny, czy pobieranie faktycznie stało.

W tej serii aplikacja nie uległa awarii. Wcześniejsze zgłoszenie awarii przez użytkownika pozostaje otwarte. W przejrzanym katalogu logów nie było zrzutu pozwalającego ustalić przyczynę ani powiązać awarii z timeoutem pobierania.

## Wnioski zastosowane w kodzie

- Usuwanie torrenta zwalnia globalną blokadę rejestru przed oczekiwaniem na sprzątanie. Sprzątanie po próbie przeniesiono poza ścieżkę startu kolejnego źródła. Zmianę pokrywają testy silnika. Jej wpływ na rzeczywiste timeouty wymaga próby na nowym EXE.
- Kolejka przechodzi przez zgodne źródła aż do powodzenia, wyczerpania kolejki lub przerwania seansu. Usunięto limit czterech prób i wspólny limit 45 s. W Fast źródło ma zwykle 25 s i może uzyskać do 45 s przy świeżym postępie wybranego pliku lub użytecznego bufora. Deklaracja seederów jest wskazówką dla rankingu. Brak statystyk oznacza stan nieznany. Rozpoznany zastój ma osobny próg 12 s.
- Wspólny ranking w Rust uwzględnia wynik wcześniejszego odtworzenia i rozkłada próby między dostawców w trybie automatycznym. Po 30 s potwierdzonego odtwarzania historia nadaje pierwszeństwo konkretnemu wydaniu w tej samej konfiguracji. Dane pobranego filmu podlegają osobnemu sprzątaniu.
- W polityce 13 podczas jednej próby odtwarzania wspólny serwer Rust sprawdza metadane do trzech innych źródeł. Każda sonda ma do 6 s. Potwierdzony kandydat może dostać pierwszeństwo po zmianie źródła. Timeout sondy pozostawia kandydata w kolejce. Po pierwszej klatce pozostałe sondy są anulowane. Na Windowsie sondy działają w tle dla źródeł dopuszczonych przez reguły VPN. [Kod sond](../stream-server/server/src/source_preview.rs)

## Stan weryfikacji i kolejne pomiary

Dla polityki 13 przeszły `cargo check` biblioteki serwera, test limitu i deduplikacji sond oraz 62 izolowane testy polityki. W tej serii brak pomiarów odtwarzania na Windowsowym EXE z polityką 10–13. Wynik 0/5 dotyczy wyłącznie polityki 9.

Po uruchomieniu nowego EXE warto powtórzyć pięć filmów i zapisać wersję polityki, czas do pierwszej klatki, czas do gotowości PL, wynik `source_previews`, powód każdej zmiany źródła oraz przypadki, w których dane urosły przed timeoutem. Próbę po kliknięciu „Spróbuj ponownie” należy oznaczyć osobno. Surowe logi są w `%LOCALAPPDATA%/stremio-native/logs`. [Skrypt raportu](scripts/Get-PlaybackStartupReport.ps1)

## Pięć seriali — 19 listopada 2026, polityka 15

Build Fast `target/local/stremio-native.exe` z 01:39:53, tryb startu Fast, jakość „Automatycznie”, wersja „Napisy”. Każdy odcinek uruchomiono z karty tytułu bez ręcznego wskazywania źródła. Czas liczony od „Oglądaj”. Wspólne okno porównania obejmuje pierwsze 120 s. Po tym oknie sesje zamknięto ręcznie, stąd tabela pokazuje także faktyczny czas do zamknięcia i pełną liczbę rozpoczętych prób.

| Serial | Identyfikator IMDb | Odcinek | Próby w 120 s / łącznie | Potwierdzone sondy / wykonane | Najwięcej pobranych danych wybranego pliku | Wynik |
| --- | --- | --- | ---: | ---: | ---: | --- |
| Breaking Bad | `tt0903747` | S01E01 — Pilot | 5 / 9 | 8 / 24 | 11 MiB | Brak klatki, zamknięty po 247,089 s |
| Better Call Saul (Zadzwoń do Saula) | `tt3032476` | S01E01 — Uno | 5 / 6 | 6 / 18 | 52 MiB | Brak klatki, zamknięty po 139,331 s |
| Czarnobyl | `tt7366338` | S01E01 — 1:23:45 | 5 / 6 | 5 / 18 | 12 MiB | Brak klatki, zamknięty po 148,562 s |
| Rozdzielenie (Severance) | `tt11280740` | S01E01 — Dobre strony piekła | 3 / 5 | 5 / 12 | 16 MiB | Brak klatki, zamknięty po 161,769 s |
| Władca Pierścieni: Pierścienie Władzy | `tt7631058` | S01E01 — Cień przeszłości | 7 / 9 | 6 / 24 | 8 MiB | Brak klatki, zamknięty po 156,062 s |

Żaden z pięciu odcinków nie pokazał pierwszej klatki. Dla 30 zakończonych prób zapisano 15 × `video_start_timeout`, 9 × `torrent_engine_timeout`, 5 × `no_download_progress` oraz 1 × `playback_error`. Pięć pozostałych prób było aktywnych podczas ręcznego zamknięcia. Aplikacja pozostała uruchomiona. Brak `session_failed` oznacza, że podczas obserwacji nie potwierdzono wyczerpania kolejek.

- W „Breaking Bad” między końcem próby 5 a początkiem próby 6 upłynęło 73,965 s. Watchdog UI zgłosił 74,111 s do odzyskania odpowiedzi. W „Rozdzieleniu” między próbami 1 i 2 upłynęło 36,803 s, a watchdog zmierzył 37,055 s. Te przerwy wymagają diagnostyki ścieżki przełączania źródła.
- Silnik odnotował bajty wybranego pliku w każdym z pięciu seansów. Po dopasowaniu żądań HTTP do prób po hashu i czasie znaleziono 24 żądania z zapisanym wynikiem ciała odpowiedzi. Dwanaście odczytów od początku pliku przekazało po 0,5–2 MiB. Wszystkie 12 odczytów przy końcu pliku zakończyło się z 0 bajtów. W „Better Call Saul”, próba 4, silnik naliczył 52 MiB wybranego pliku i wysłał MPV 1,5 MiB od początku, ale żądanie ostatnich 12 324 bajtów zostało przerwane bez danych po 19,821 s. W innej próbie MPV zwrócił `loading failed`. To pomiar żądań z telemetrią ciała odpowiedzi, a część prób zatrzymała się wcześniej.
- W czasie pomiaru opcja „Faster playback while downloading” była wyłączona (`Playback assist setting updated enabled=false`). Jej ścieżka próbuje pobierać początek i okolice indeksu kontenera równolegle. Próba z opcją włączoną i wyłączoną na tym samym odcinku pozwoli sprawdzić, czy pojawi się pierwszy bajt końcowego zakresu i pierwsza klatka.
- Sondy 1+3 potwierdziły metadane w 30 z 96 sprawdzeń, a mimo tego nie było pierwszej klatki. W logach zapisano liczbę wyników dodatnich, bez identyfikatora promowanego źródła. Ten pomiar pozwala ocenić dostępność metadanych w tle, a wpływ na czas i skuteczność startu wymaga próby porównawczej.

**Następna iteracja:** te same pięć seriali, sezon 1, odcinek 2 każdego serialu. Zachować Fast, jakość „Automatycznie” i „Napisy”. Porównać odsetek pierwszych klatek do 120 s, liczbę rozpoczętych prób, przerwy między próbami oraz dostępność danych w zakresie żądanym przez MPV. Zaznaczyć trafienia historii źródeł i różnice w dostępności paczek sezonowych.

[Logi pięciu sesji](artifacts/series-windows-20261119-103222/episodes.jsonl) · [Wyniki Androida](../../Pajdflix-android/TESTY-DOBIERANIA-ZRODEL.md)

### Powtórka z pobieraniem końca pliku

Na tym samym EXE włączono „Szybsze odtwarzanie podczas pobierania”. W `Better Call Saul` S01E01 czwarta próba ponownie wybrała wydanie Torrentio 720p o hashu zaczynającym się od `42dd1bf18d45`, z tym samym indeksem pliku 0. Poprzednio MPV dostał 0 bajtów z ostatnich 12 324 bajtów przez 19,821 s. Po włączeniu opcji dostał ten sam zakres w 0,972 s. Pierwsza klatka pojawiła się po 81,146 s od kliknięcia i 30,331 s od początku tej próby. Odtwarzanie potwierdzono w oknie, a log potwierdził automatyczny wybór zewnętrznych polskich napisów. Odtwarzacz oferował jedną, hiszpańską ścieżkę audio, więc wynik potwierdza start obrazu i napisów, a język oryginalny pozostaje niespełniony. Sesja z włączoną opcją zaczyna się od `c4bb11ec`. Dostępność danych u peerów mogła się zmienić między próbami.

W kodzie librqbit przeniesiono rejestrowanie czytnika końca pliku przed oczekiwanie na pierwsze bajty. Zmieniono też pozycję dodatkowego czytnika na ostatnie 256 KiB w dużych plikach. Poprzednio początek tego odczytu mógł wypaść dalej od końca niż 32 MiB wyprzedzenia librqbit. Żądanie MPV dotyczące konkretnego końcowego zakresu używa własnego czytnika. [Kod silnika](../stream-server/enginefs/src/backend/librqbit.rs)

„Fight Club” w tej samej konfiguracji nie pokazał pierwszej klatki. Do ręcznego zamknięcia po 761,175 s odnotowano 16 rozpoczętych prób, w tym przerwę od końca próby 7 do początku próby 8 trwającą 298,106 s. Watchdog odnotował 298,298 s bez odpowiedzi UI. Ten czas jest przerwą między próbami, nie jest limitem źródła. Sesja zaczyna się od `1abfbd34`. Obie powtórki odbyły się na EXE sprzed powyższej poprawki silnika.

### Następny build do pomiarów

Przy automatycznym przełączaniu ponowna ocena kolejki i zapis nieudanego wydania odbywają się poza pętlą UI. `failover_requested` oznacza decyzję o przełączeniu, a `failover_timing` mierzy ocenę kolejki i czekanie na obsługę przez UI. `playback_switch_prepared` mierzy rozwiązywanie źródła, etap potwierdzenia, zlecenie zatrzymania i przygotowanie przełączenia. Zlecenie zatrzymania i zakończenie sprzątania mają osobne znaczenie.

W trybie „Napisy” źródło z samymi ścieżkami jawnie opisanymi jako tłumaczenie może zostać pominięte z powodem `original_audio_unavailable`. Sama etykieta języka nie rozstrzyga, czy ścieżka jest oryginalna. Automatyczny wybór w tym trybie korzysta z pobranych polskich napisów, a podczas opóźnienia odtwarzacz informuje, że można kontynuować oglądanie.

Do porównania 1+3 uruchom nowy EXE po całkowitym zamknięciu poprzedniej instancji. Domyślnie sondy są włączone. Próba kontrolna uruchomiona z `PAJDFLIX_SOURCE_PREVIEWS=off` wyłącza sondy w tym procesie. Log sesji zawiera `source_previews_enabled`, a `failover_timing` zapisuje `next_selection_id` i `promoted_by_preview`.

## Pomiar progów startu w konsoli

W 13 kontrolowanych scenariuszach BitTorrent na Windowsie konsola wykonała 45 uruchomień i zapisała 83 próby źródeł. Mierzony wynik to chwila otrzymania próbek z obu końców pliku. Lista 10 filmów i 10 odcinków nie zwróciła źródeł z powodu 40 błędów połączeń z dodatkami w środowisku testowym. Do porównania pierwszej klatki przez MPV potrzebne są działające połączenia i wersje bazowa oraz eksperymentalna.

- Przy martwym źródle głównym i potwierdzonych danych zapasowego próg 15 s skrócił czas do próbek z około 25 s do 15 s. Gdy główne źródło dostarczyło metadane po 12 s, próg 15 s zachował je w obu powtórzeniach. Próg 10 s przełączył na zapasowe, które również dostarczyło próbki.
- Gdy działał dopiero czwarty kandydat, próbki pojawiły się po 75,1 s przy 1+0, 65,1 s przy 1+1, 40,0 s przy 1+2 i 15,0 s przy 1+3. W tym scenariuszu wyższa liczba sond pozwoliła potwierdzić źródło wcześniej. Gdy działał dopiero piąty kandydat, obie polityki dotarły do działającego źródła.
- Gdy wymagany zakres głównego źródła ruszył po 16 s, próg zastoju 8 s przełączył próbę po około 15 s. Progi 12 i 18 s pozwoliły dokończyć odczyt na głównym źródle. Przy zastoju z potwierdzonym zapasowym 12 s dało próbki około 6 s wcześniej niż 18 s.
- Dwie izolowane próby z oknem 60 s odzyskały odczyt po 32,1 i 48,2 s. Obie wcześniej kończyły się po 25 s. Porównanie czasu czekania i przełączenia na żywej kolejce wymaga kolejnej serii.

Do pierwszej próby z odtwarzaczem wybrano 15 s bez metadanych z potwierdzonym zapasowym, przy 12 s zastoju i 1+3. Skrypt konsoli porównuje ten wariant z bazowym na zapisanej liście, ze zmienną kolejnością A/B i osobnym procesem dla każdej próby.

[CSV sesji](../../Pajdflix-android/artifacts/pajdflix-testy-progow-sesje.csv) · [CSV prób](../../Pajdflix-android/artifacts/pajdflix-testy-progow-proby.csv) · [Instrukcja testera](../stream-server/source-lab/README.md)

### Powtórka z wygasającym źródłem zapasowym

Próg 15 s przeszedł dwie próby ze stale dostępnym zapasowym, skracając odczyt z około 17 s do 15 s. W dwóch powtórzeniach, w których sonda odczytała dane zapasowego, a jego peer przestał przyjmować nowe połączenia po 8 s, wynik spadł z 2/2 dla polityki bazowej do 0/2 dla progu 15 s. Główne źródło w wariancie bazowym dostarczyło dane po 17 s. Próby z samymi metadanymi zapasowego nie uruchomiły wczesnego przełączenia.

Próg 20 s miał ten sam problem, gdy główne źródło potrzebowało 22 s. Polityka bazowa uzyskała próbki po 22,0 s, a wariant 20 s wyczerpał oba źródła po 45,0 s. Przed testem w odtwarzaczu trzeba zweryfikować wariant, który utrzymuje próbę główną do chwili potwierdzenia, że alternatywa nadal dostarcza dane w momencie przejścia. Powtórka pobrania kolejek dla 20 tytułów zakończyła się 40 błędami połączeń z dodatkami.

[CSV ponownej serii A/B](../../Pajdflix-android/artifacts/pajdflix-testy-trwalosci-sesje.csv) · [CSV prób](../../Pajdflix-android/artifacts/pajdflix-testy-trwalosci-proby.csv)

### Przełączenie po potwierdzeniu odczytu

Tester pozostawia główne źródło aktywne, a po progu 15 s uruchamia pełny odczyt próbek zapasowego z budżetem 4 s. Pierwsze źródło, które dostarczy próbki wymaganych zakresów, wygrywa. Przy nieudanym odczycie sonda zapasowego traci pierwszeństwo w kolejce. Zapasowe może dostać zwykłą próbę później.

Gdy zapasowe zniknęło po udanej sondzie, nowy wariant doczekał się danych głównego po około 17 s. Proste przełączenie po 15 s kończyło się timeoutem po około 40 s. Przy trwałym, szybkim zapasowym nowy odczyt zachował wynik około 15 s. Dla zapasowego potrzebującego około 3 s próba z budżetem 4 s miała próbki po 18 s. Budżet 1 s sprowadził wynik do około 28 s po zwykłym przełączeniu.

Gdy pierwsze zapasowe zniknęło, a drugie pozostawało dostępne, wariant z potwierdzeniem osiągnął około 25 s. Następna próba powinna sprawdzić, czy potwierdzenie drugiego zapasowego przed upływem głównego limitu skróci ten czas przy zachowaniu skuteczności.

[CSV sesji](../../Pajdflix-android/artifacts/pajdflix-testy-potwierdzenia-sesje.csv) · [CSV prób](../../Pajdflix-android/artifacts/pajdflix-testy-potwierdzenia-proby.csv)

### Drugie potwierdzenie zapasowego

W testerze drugą pozytywnie sprawdzoną alternatywę potwierdzamy po zakończeniu pierwszego potwierdzenia. Drugie mieści się w pozostałym czasie do 25 s głównej próby. Gdy pierwsze zapasowe zniknęło, drugie dostarczyło próbki po około 19 s przy szybkim źródle i po 22 s przy wolniejszym. Z jednym potwierdzeniem odpowiednie czasy wyniosły 25 i 28 s. Jeśli główne źródło dostarczy próbki podczas drugiego potwierdzenia, kończy próbę od razu.

W trakcie prac wykryto, że odrzucenie wyniku sondy po skróconym drugim potwierdzeniu przesuwało działające źródło w kolejce. Czas wzrósł do 53 s. Po zachowaniu kolejności zwykłego przełączania wynik wrócił do około 28 s.

Pomiar pierwszej klatki na Windowsie wymaga pilotażu 30–50 tytułów i docelowej serii co najmniej 150 par na platformę. Jedna para to dwa uruchomienia tego samego tytułu przy tej samej liście źródeł. Kryterium skuteczności i plan oszacowania liczby prób dla czasu startu są opisane w README testera.

[CSV końcowe](../../Pajdflix-android/artifacts/testy-drugiego-potwierdzenia-final/sesje-A-B.csv) · [Plan pomiaru](../stream-server/source-lab/README.md)

### Polityka 17 w odtwarzaczu

Tryb Fast przy automatycznym doborze może uruchomić wspólne potwierdzenie po 15 s bez metadanych. Wspólny serwer sprawdza maksymalnie dwa świeżo potwierdzone źródła, kolejno, do 4 s na każde w granicach pozostałego czasu głównej próby. Gdy zapasowe dostarczy próbki, MPV dostaje dokładnie jego identyfikator, o ile sesja nadal nie ma pierwszej klatki i źródło jest w kolejce.

Do A/B uruchom ten sam build w dwóch osobnych procesach. W wariancie kontrolnym ustaw przed startem `$env:PAJDFLIX_SOURCE_HANDOFF = 'off'`. Log `session_start` zapisuje `source_handoff_enabled`, a `source_handoff_started` i `source_handoff_finished` zapisują przebieg potwierdzenia.

### Różne warunki źródeł i dekodowania

Tester konsolowy wykonał 87 uruchomień w 28 scenariuszach. Zapisano 77 odczytów próbek i 10 timeoutów, w tym próby z celowo niedostępnymi źródłami i warianty z agresywnym przełączaniem. Gdy pierwsze zapasowe zniknęło, szybkie drugie skróciło czas z 25 do 19 s, a wolniejsze z 28 do 22 s. Gdy żaden z czterech kandydatów nie działał, kolejka wyczerpała się po około 100 s.

W osobnym pomiarze biblioteka libmpv z buildu Windows wyrenderowała obraz w 28 z 30 uruchomień. W dwóch ujemnych próbach podano HTTP 404 i uszkodzony plik. Próby obejmowały MP4 z indeksem na początku i końcu, MKV, WebM, HEVC 10-bit, opóźnienia odpowiedzi HTTP i wznowienie. Opóźnienie odczytu końca MP4 o 1,25 s podniosło czas do ramki z 62 ms do 1,31 s.

Na tym samym pliku MP4 w czterech parach świeżych procesów domyślnie wybrane napisy osadzone przesuwały pierwszą ramkę do 1,65–4,27 s. Po otwarciu wideo z odroczonym wyborem napisów pierwsza ramka pojawiała się po 32–41 ms, a pierwszy tekst był dostępny 246–250 ms po włączeniu ścieżki. Następny eksperyment powinien sprawdzić odroczony wybór napisów w Pajdflixie przy równoległym wyszukiwaniu polskich napisów.

Próba aplikacji uruchomionej automatycznie zakończyła się błędem systemowym `os error 5` przed otwarciem filmu. Pomiar programowego renderera libmpv nie zawiera kosztów interfejsu Pajdflix.

[CSV konsoli](../../Pajdflix-android/artifacts/testy-roznorodne-polityka17/sesje-A-B.csv) · [CSV renderera libmpv](artifacts/mpv-start-polityka17/libmpv-sesje.csv)

### Lilja 4-ever, polityka 17

W sesji `ab6732ae` uruchomiono 13 prób. Pierwsza klatka się nie pojawiła. Użytkownik zamknął sesję po 802,7 s. Nie zarejestrowano wyczerpania kolejki ani blokady miejsca. Wszystkie próby wznawiały film od około 6:50. W rankingu była m.in. pozycja 40, lecz log nie podaje pełnej liczby zgodnych źródeł.

Trzecia próba (720p BluRay) przesłała MPV 1 MiB od początku pliku. Żądanie ostatnich 62 876 bajtów zakończyło się po 42,3 s bez danych. To najbardziej obiecujące odnotowane źródło. Log nie potwierdza, że udostępniłoby wymagany zakres przy dłuższym oczekiwaniu. Jedna sonda potwierdziła próbki kolejnego wydania 1080p, lecz pełna próba także skończyła się bez obrazu.

Watchdog potwierdził najdłuższy brak responsywności interfejsu przez 121,1 s. Dwa inne zacięcia zbiegły się z obsługą aktualizacji modelu i trwały około 25,8 oraz 48,5 s. Log wskazuje etap pracy, ale nie zawiera stosu wątku interfejsu. W niektórych próbach aktywne 25 s watchdog zajęło przez przerwy ponad minutę czasu użytkownika.

Najdłuższe zacięcie zaczęło się tuż po przełączeniu z próby 8 na 9. W trakcie blokady serwer nadal logował pracę trackerów. Po odzyskaniu odpowiedzi zadania pętli Slint miały około 121 s zwłoki. Sesja nie zarejestrowała zdarzeń nowego potwierdzania zapasowych. Sama oś czasu nie identyfikuje funkcji, która zatrzymała interfejs.

Zapisy oznaczeń odtworzenia, zakończenia i ukończenia w cache trafiają teraz do jednego pracownika w tle. Wcześniej były wykonywane synchronicznie, w tym pod blokadą sesji dostępną z wątku UI. Sprawdzono w izolacji, że zablokowany zapis nie zatrzymuje dodawania następnego zadania i że kolejność zamknięcia oraz ponownego otwarcia pozostaje zachowana. Watchdog nowego buildu raportuje osobno zmianę źródła, obsługę modelu odtwarzacza i projekcję listy źródeł. MPV loguje spowolnione polecenia `stop` i `load`. Do potwierdzenia przyczyny zacięcia potrzeba ponownej próby w aplikacji.

W kolejnych porównaniach pierwszeństwo ma odsetek sesji z obrazem. Dla tego filmu warto sparować ten sam torrent 720p z odtwarzaniem od początku i wznowieniem, mierząc każdy wymagany zakres. Diagnostyka interfejsu powinna ustalić, która operacja aktualizacji modelu zatrzymuje Slint, zanim zaczniemy kolejny raz dostrajać progi źródeł.

[CSV prób Lilja 4-ever](artifacts/lilja-4-ever/proby.csv)

### Ranking i ostatnia sonda zapasowa, 28.11.2026

Tester wykonał 30 uruchomień i 58 prób źródeł w sześciu scenariuszach lokalnych. Każdy scenariusz miał dwa powtórzenia ze zmienioną kolejnością wariantów. Porównano sumy kontrolne wejść, aby potwierdzić tę samą listę kandydatów dla wszystkich wariantów danego powtórzenia. Wszystkie sesje zakończyły się odczytem próbek. Czasy liczone są do próbek z początku i końca pliku w testerze.

| Scenariusz sond 1+3 | Według rankingu | Ostatnia sonda od innego dostawcy |
|---|---:|---:|
| Działa czwarte wydanie w kolejce | 6,0 s | 40,1 s |
| Działa piąte wydanie od innego dostawcy | 35,2 s | 6,0 s |
| Działa główne wydanie | 0,23 s | 0,22 s |

Mediana przy działającym dużym REMUX-ie wyniosła 0,21 s dla kolejności według deklarowanych seederów i około 70,2 s dla Smart oraz kolejności według rozmiaru. Przy działającym małym WEB-DL Smart i rozmiar uzyskały około 0,2 s, a kolejność według seederów 70,2 s. Gdy działał środkowy WEB-DL, każdy wariant potrzebował dwóch prób i około 35,2 s. Deklarowana jakość w scenariuszach była stała.

Stała rezerwacja sondy ma koszt wyparcia wysoko ocenionego kandydata. Kolejny wariant testowy może sprawdzić uzupełnianie miejsca zwolnionego przez nieudaną sondę, przy maksymalnie trzech równoległych sondach. Ocena rankingu dla rzeczywistych tytułów wymaga pełniejszych list i oznaczeń wyniku dla poszczególnych źródeł. W próbie pobrania list dla dwóch filmów i dwóch odcinków dodatki nie odpowiedziały. Archiwum 248 prób nie zawierało sesji z potwierdzoną pierwszą klatką i co najmniej dwoma zmierzonymi wydaniami tej samej jakości, które spełniały kryteria porównania.

[Podsumowanie CSV](artifacts/testy-rankingu-i-sond-20261128/podsumowanie.csv) · [Zestawienie sesji](artifacts/testy-rankingu-i-sond-20261128/sesje-A-B.csv) · [Wiersze prób](artifacts/testy-rankingu-i-sond-20261128/proby-A-B.csv)

### Uzupełnianie sond i ważność wyniku

Dopisano 64 uruchomienia i 101 prób źródeł. Łączny zbiór zawiera 94 uruchomienia i 159 prób. W nowej rundzie odczytano próbki w 56 uruchomieniach, a osiem kontroli z samymi niedostępnymi źródłami zakończyło się timeoutem. Porównano sumy kontrolne wejść dla 18 zestawów A/B. W teście uzupełniania wolnego miejsca zawsze działały najwyżej trzy równoległe sondy.

| Porównanie | Wariant bazowy | Wariant testowy |
|---|---:|---:|
| Sprawna sonda kończy się przed resztą przy progu 2 s | 5,13 s | 2,02 s po wcześniejszym udostępnieniu wyniku |
| Działa piąte wydanie przy progu 2 s | 35,14 s | 6,22 s po uzupełnieniu miejsca |
| Działa piąte wydanie przy progu 22 s i potwierdzeniu na żywo | 35,22 s | 22,02 s po uzupełnieniu miejsca |
| Działa czwarte wydanie, porównanie progu 22 i 19 s | 35,03 s | 19,01 s przy progu 19 s |

Porównania uzupełniania obejmowały po dwa powtórzenia. Przy progu 22 s czwartą, sprawną sondę kończono po około 0,2 s. Jej wynik tracił ważność po 20 s, więc zamiennik doczekał się zwykłej próby dopiero po około 35 s. Sama wcześniejsza publikacja wyniku nie zmieniała tego przebiegu. Piąte wydanie sondowane około 6 s dawało wynik ważny przy progu 22 s i wtedy przechodziło potwierdzenie.

Porównanie 19 i 22 s wykonano po jednej parze na scenariusz. Gdy zapasowe wydanie po sondzie znikało, próg 19 s uruchamiał potwierdzenie, które wygasało. Przy obu progach próbki dostarczało główne wydanie po około 24 s. Wynik wskazuje dwie osobne hipotezy do wdrożenia próbnego w odtwarzaczu, czyli uzupełnienie jednej wolnej sondy oraz odświeżenie sprawdzenia zapasowego, którego wynik wygaśnie przed progiem przełączenia. Pomiar lokalny dotyczył odczytu próbek, a pomiar pierwszej klatki i płynności wymaga odtwarzacza.

### Wdrożenie dodatkowej sondy w obu odtwarzaczach

Wspólny silnik uruchamia do trzech sond w kolejności rankingu i przekazuje każdy wynik po jego uzyskaniu. Gdy jedna sonda nie dostarczy próbek, a brakuje świeżego wyniku odpowiedniej jakości, silnik może raz uzupełnić zwolnione miejsce. Od uruchomienia dodatkowej sondy do potwierdzenia wydania obowiązują dotychczasowe progi startu oraz kontrola jakości. Log `source_previews` zawiera teraz identyfikator sprawdzonego źródła oraz pole `supplemental`.

Powtórka A/B korzystała z kodu używanego przez Windows i Androida. Pięć par miało identyczne wejścia w obrębie każdej pary. Gdy działało piąte wydanie 1080p, czas do próbek spadł z 35,04 s do 22,03 s. Sprawny wynik dostępny przed resztą sond skrócił czas z 5,14 s do 2,02 s przy progu 2 s testera. Gdy działało czwarte wydanie, zachowało ono miejsce w pierwszej partii. Przy samych niedostępnych wydaniach dodatkowa sonda zakończyła się bez wyniku, a główna próba wygasła po około 35 s w obu wariantach. Wszystkie sesje mieściły się w limicie trzech równoległych sond.

[CSV sesji](artifacts/wspolne-sondy-20261128/sesje-A-B.csv) · [CSV prób](artifacts/wspolne-sondy-20261128/proby-A-B.csv)

### Odświeżanie zapasu i ograniczenie sond podczas postępu

Polityka 22 daje pierwszeństwo świeżym wynikom. Po osiągnięciu progu przełączenia jeden wynik sprzed 20–40 s może uzasadnić ponowny odczyt. Przełączenie wymaga potwierdzenia próbek, a potwierdzanie ustaje po pojawieniu się metadanych głównego wydania. Budżet wynosi do 4 s na potwierdzenie i mieści się w budżecie głównej próby. Czekanie na miejsce w limicie trzech sond raportowane jest jako `busy`.

Podczas ciągłego odczytu potrzebnego zakresu silnik odkłada dodatkową sondę. Gdy postęp ustanie w oknie pierwszej partii, może ją uruchomić w pozostałym budżecie. Test jednostkowy sprawdza odroczenie, wznowienie po zastoju oraz wygaśnięcie rezerwy.

Wszystkie 20 lokalnych sesji A/B zakończyło się odczytem próbek. Mediana dla scenariusza z dostępną alternatywą o wygasłej sondzie spadła z 35,02 s do 22,02 s w 1080p oraz z 45,03 s do 30,03 s w 4K. Gdy zapas zniknął lub główne źródło ruszyło w trakcie potwierdzania, główne źródło wygrało w obu wariantach i czas do próbek zmienił się najwyżej o 20 ms w tej serii. Dodatkowe trzy pary na końcowej wersji powtórzyły wynik. W jednej sesji kontrolnej 1080p między końcem pierwszej próby a otwarciem następnej minęło 5,65 s, co podniosło czas do próbek do 40,67 s.

Do pomiaru w odtwarzaczu użyj `scripts/Get-PlaybackStartupReport.ps1 -SessionCsvPath <plik>` z logami Windowsa lub z katalogiem zawierającym logi z telefonu wskazanym przez `-LogDirectory`. Raport zapisuje jakość pierwszej próby i pierwszej klatki, czas od kliknięcia oraz wynik pierwszej minuty. Zawieszenie na co najmniej sekundę liczy się jako zacięcie. Zamknięcie, pauza, przewinięcie lub brak końca obserwacji mogą pozostawić sesję bez pełnego pomiaru minuty. Na Windowsie `PAJDFLIX_SOURCE_TUNING=off` przed startem procesu wybiera wariant kontrolny. W debuggowalnym Androidzie odpowiednikiem jest plik `files/disable-source-tuning`. Wariant zapisuje się jako `source_tuning_enabled`.

[CSV sesji](artifacts/odswiezenie-sond-20261128/sesje-A-B.csv) · [CSV prób](artifacts/odswiezenie-sond-20261128/proby-A-B.csv) · [Powtórka](artifacts/odswiezenie-sond-20261128/sesje-powtorka.csv) · [Testy regresji](artifacts/odswiezenie-sond-20261128/regresje-odtwarzania.csv)

### Pomiar przerwy między źródłami i osobne warianty A/B

Tester zapisuje osobno czas domykania poprzedniej próby, zapisu jej wyniku, wyboru kolejnego źródła, sprawdzenia miejsca, zatrzymania silnika, sprzątania i ponownego otwarcia silnika. W 12 kolejnych sesjach z kontrolowanymi źródłami wystąpiły cztery przełączenia z przerwami 0, 1, 1 i 0 ms. Przerwa 5,65 s z pojedynczej wcześniejszej powtórki się nie pojawiła.

W 163 historycznych przełączeniach Windowsa mediana od zgłoszenia zmiany do rozpoczęcia kolejnej próby wyniosła 6 ms, a maksimum 1212 ms. Kolejka interfejsu miała maksimum 1204 ms. Weryfikacja źródła osiągnęła najwyżej 24 ms, a ranking 18 ms. Nowe zdarzenie `player_load_dispatched` wyznacza koniec pomiaru w `-CsvPath`. Wolne sprawdzenie miejsca i otwarcie torrenta trafiają do logu wspólnego serwera jako `playback_storage_preflight` i `playback_engine_open`. Sprzątanie zapisuje `playback_storage_cleanup` z czasem oczekiwania i wykonania.

Ustaw `PAJDFLIX_SOURCE_REFRESH=off` przed startem procesu Windows, aby wyłączyć odświeżanie. Ustaw `PAJDFLIX_SOURCE_REFILL_DEFERRAL=off`, aby wyłączyć odraczanie dodatkowej sondy. Wspólny przełącznik `PAJDFLIX_SOURCE_TUNING=off` nadal wyłącza obie zmiany. `-SessionCsvPath` eksportuje oba ustawienia. Kontrolę postępu sprawdzono też na identycznej kolejce z wymuszonym stałym dopływem danych i następującym po nim zastojem.

[CSV sesji](artifacts/pomiar-przelaczen-20261128/sesje-A-B.csv) · [CSV etapów prób](artifacts/pomiar-przelaczen-20261128/proby-A-B.csv)

### Potwierdzanie zapasu w 1080p przy 0 B

Polityka 23 uruchamia potwierdzenie zapasu po około 22 s, jeśli główne źródło w 1080p ciągle ma 0 B. Wspólny serwer sprawdza postęp wybranego pliku i dane przekazane do odtwarzacza. Jeżeli główne źródło zaczyna dostarczać dane, potwierdzenie zapasu jest anulowane. Przy pustej liście sprawnych zapasów obowiązuje limit 35 s bez danych. Profile pozostałych jakości zachowują dotychczasowe reguły.

W trzech kontrolowanych parach tester skrócił czas do próbek z 27,24 s do 22,02 s przy metadanych głównego źródła i działającym zapasie. Gdy główne źródło ruszyło podczas potwierdzania, oba warianty zachowały je i dały próbki po 23,23 s. Bez sprawnego zapasu oba warianty osiągnęły timeout po około 35 s. Wyniki mierzą odczyt próbek lokalnych.

[CSV sesji](artifacts/potwierdzenie-przy-0-b-20261128/sesje-A-B.csv) · [CSV prób](artifacts/potwierdzenie-przy-0-b-20261128/proby-A-B.csv)
## Porównanie limitu 12 sond z obecnym harmonogramem Windows

Zacznij od sześciu odcinków z porównania z 1 grudnia. Po ustawieniu profilu Szybki zamknij Pajdflix i uruchom:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$env:USERPROFILE\source\repos\Pajdflix\stremio-native\scripts\Test-PlaybackSourceSelection.ps1"
```

Skrypt przeprowadzi 12 prób. Gdy w porównywalnej parze zagra tylko jeden wariant, skrypt powtórzy tę parę z odwróconą kolejnością i zapisaną listą źródeł. Jedna próba ma do 8 minut na start oraz obserwację po starcie. Wyniki pilota znajdziesz w `wnioski.txt`, a wyniki ponowionych par w `pilot-powtorki.txt` w katalogu pierwszej serii. `-PlanOnly` pokazuje sześć odcinków i kolejność przed uruchomieniem.

W raporcie pilot sprawdza poprawny start, czasy pierwszej klatki, pozycję zwycięzcy na początkowej liście sond i odstęp od potwierdzenia danych w sondzie do użycia tego źródła przez odtwarzacz. Pomiar pozostaje pusty, jeśli zwycięskiego źródła nie można powiązać z daną kolejką lub zdarzeniem. W tych pełnowymiarowych odcinkach materiał o zmierzonej długości poniżej 5 minut dostaje status `short_episode_material` i nie zalicza odtworzenia. Większy zestaw poniżej służy do sprawdzenia, czy wniosek z pilota powtarza się na kolejnych tytułach.

W ustawieniach Pajdflixa wybierz profil startu Szybki. Zamknij aplikację i uruchom w PowerShellu.

```powershell
$repo = "$env:USERPROFILE\source\repos\Pajdflix\stremio-native"
$tester = "$repo\scripts\Test-PlaybackBenchmark.ps1"
powershell.exe -NoProfile -ExecutionPolicy Bypass -File $tester -Experiment ProbeCap
```

Warianty to `cap-12` (9 → 12) i `cap-20` (9 → 12 → 20, czyli obecny harmonogram). Pełny zestaw ma 24 tytuły i 48 prób. Skrypt sprawdza aktualność Fast buildu przed serią, a potem używa tej samej kompilacji, izolowanych profili, czystego cache i jednej zapisanej listy źródeł na parę. Pierwszy wariant zmienia się naprzemiennie. Domyślnie próba daje 45 s na znalezienie źródeł, 8 min na start oraz czas na obserwację pierwszej minuty po starcie. Pełną serię można zostawić na noc. Szybka kontrola używa tych samych ustawień z `-CaseLimit 2 -PlaybackTimeoutMinutes 3`. Sam plan pokazuje `-PlanOnly`.

Skrypt wypisuje katalog `artifacts\benchmark-probecap-…`. W trakcie pracy można sprawdzać wyniki w drugim PowerShellu:

```powershell
$repo = "$env:USERPROFILE\source\repos\Pajdflix\stremio-native"
$tester = "$repo\scripts\Test-PlaybackBenchmark.ps1"
$run = (Get-ChildItem "$repo\artifacts" -Directory -Filter 'benchmark-probecap-*' |
    Sort-Object Name -Descending | Select-Object -First 1).FullName
powershell.exe -NoProfile -ExecutionPolicy Bypass -File $tester -StatusRun $run
```

W tej samej konsoli użyj `-StopRun $run`, żeby bezpiecznie przerwać, i `-ResumeRun $run`, żeby wznowić po wyjściu testera. Wznowienie korzysta z tego samego EXE i ponawia niedokończoną parę z jej listą źródeł, jeśli została zapisana.

Skrypt sam podsumowuje serię w konsoli i w pliku `wnioski.txt`. `comparison.json` podaje liczbę startów potwierdzonych 30 sekundami odtwarzania. `audit.json` zawiera też czasy do pierwszej zweryfikowanej klatki, przyczyny wykluczenia, medianę różnic par i identyfikatory tytułów, dla których ruszył tylko jeden wariant. `results.csv` i `pairs.csv` nadają się do dalszej analizy w Excelu. W odcinkach tester wymaga potwierdzenia pliku przypisanego do oczekiwanego odcinka. Puste pole liczby aktywnych sond oznacza brak pomiaru.

Przy analizie sprawdź liczbę porównywalnych par i ile razy `cap-20` przekroczył 12 aktywnych sond. Następnie porównaj liczbę potwierdzonych startów w pełnym budżecie oraz do 30, 60 i 120 s. Przy powtórce pojedynczego tytułu użyj `-CaseId` i `-ReplaySnapshotsFrom` ze ścieżką starej serii. Jeśli poprzednio ten tytuł zaczynał od `cap-12`, dodaj `-ReverseOrder`. Parametr `-PlanOnly` pokazuje kolejność przed uruchomieniem.

