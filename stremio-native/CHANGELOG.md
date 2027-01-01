# Changelog

## 1.3.1 (2027-01-01): szybszy wybór żywego źródła

- Torrent bez listy plików (metadanych) jest zastępowany po 10 s zamiast 35 s, także w szybkim starcie, ale tylko gdy inne źródło w tej sesji pokazało, że sieć działa. Trafia na koniec kolejki i dostaje drugą, pełną próbę, gdy reszta zawiedzie.
- Takie źródło jest przez 6 godzin ustawiane za innymi dla całego tytułu (każdego odcinka i każdego dodatku z tym samym hashem). Gdy później zagra, kara znika.
- Wyniki sond źródeł układają kolejkę przez 5 minut, a nie tylko 20 s: źródła z metadanymi idą wyżej, puste sondy niżej.
- Ustawienie „Szukaj źródeł przez DHT” (Ustawienia → Streaming) wreszcie działa: po ponownym uruchomieniu główna sesja torrentów szuka osób z plikiem także przez DHT, nie tylko przez trackery (pomaga przy starszych wydaniach z martwymi trackerami). Wcześniej przełącznik był ignorowany. Wysyłanie dalej jest wyłączone, nie przyjmujemy połączeń po dane, tablica DHT nie jest zapisywana na dysk. Krótkie sondy źródeł i testy zostają bez DHT.
- Ręcznie wybrane tempo napisów wraca na „Auto” po wybraniu innych napisów.
- Kara za brak metadanych znika, gdy sonda później znajdzie listę plików tego torrenta. Nie dotyczy źródeł HTTP/debrid.
- Źródła bez numeru pliku (np. część wyników Torrentio) są teraz zapamiętywane po udanym odtworzeniu i karane po porażce. Wcześniej nie miały identyfikatora.
- DHT nie wyłącza się już po kilku sekundach na Windows. Biblioteka librqbit-dht traktowała błędy pojedynczych pakietów UDP (10054 „połączenie zamknięte przez zdalnego hosta”, 10040 „datagram większy niż bufor”) jako koniec gniazda. Łatka: `vendor/librqbit-dht/PATCHES.md`.
- Linki dodatków do stron (np. „Nothing here? Hunt it down”) nie są już wybierane automatycznie jako film i nie dostają premii „startuje od razu”. Można je dalej otworzyć ręcznie.
- Gdy pierwsze źródło padło jeszcze przed załadowaniem, kolejne startowało bez nadzoru: bez limitu czasu, bez zmiany źródła i bez wpisów w `playback.jsonl`. Teraz nadzór startu powstaje przy następnym źródle.
- Torrent, którego właściwy plik szybko rośnie (od 256 KB/s), dostaje limit 60 s zamiast 35 s, nawet zanim odtwarzacz zacznie czytać. Wcześniej źródło z 46 osobami i 2,5 MB/s było odcinane dokładnie w chwili, gdy się rozpędziło. Jedna wolniejsza próbka nie odbiera już tego limitu: szybki transfer liczy się przez 18 s, o ile plik dalej rośnie.
- Początek filmu nie czeka już na jednego wolnego peera. librqbit dawał pierwszy kawałek pliku pierwszej osobie, która zaczęła wysyłać, i odbierał go dopiero po ~10× średnim czasie kawałka. Szybsi peerzy ściągali w tym czasie resztę okna (Fight Club: 29,6 MB), a odtwarzacz nie dostawał żadnego bajtu. Teraz szybszy peer przejmuje kawałek, na który czeka odtwarzacz, po 2× swoim średnim czasie (min. 4 s). Łatka: `vendor/librqbit/PATCHES.md`.
- Torrent nie stoi już minutami w „przygotowaniu”. Na Windows pobierane pliki są teraz plikami rzadkimi (sparse). Wcześniej zapis kawałka przy końcu filmu (indeks MP4/MKV, miejsce wznowienia) kazał systemowi zapisać zera w całym pliku przed nim: do 255 s blokady, w tym czasie odtwarzacz nie dostawał danych, choć były już na dysku.
- Sprawdzanie danych już zapisanych na dysku wstrzymuje zegar próby najwyżej na 20 s (było 60 s).

## 1.3.1: dopasowanie napisów do pliku

- Program czyta czasy pobranych napisów i porównuje je z długością filmu. Ścieżka, której dialogi kończą się po końcu filmu, a pasują po przeliczeniu 23,976 → 25 kl./s (albo 24 → 25), dostaje w mpv poprawione tempo (`sub-speed`). Napisów, które już pasują, program nie rusza.
- Automatyczny wybór polskich napisów woli ścieżkę pasującą do pliku. W menu przy każdej ścieżce jest dopisek: „pasuje do filmu”, „dopasowane tempo” albo „nie pasuje do filmu”.
- Te same napisy z dwóch dodatków pojawiają się w menu raz.
- Menu napisów: przesunięcie ±120 s (było ±10 s), przyciski « » o 5 s, przycisk „Tempo napisów” (Auto / normalne / 23,976 → 25 / 25 → 23,976). Skróty Shift+G i Shift+H przesuwają o 5 s.
- Tempo napisów wraca do normalnego przy każdym nowym pliku.
- Log zapisuje ręczne zmiany przesunięcia i ścieżki oraz każdą korektę tempa (`subtitle_sync_speed_applied`).

## 1.0.1

- Strona główna ma przełącznik Filmy / Seriale: każda zakładka pokazuje tylko swój katalog.
- Strona główna zaczyna się od rzędu „Oczekiwane tytuły”: ostatnie duże premiery, które już wyszły.
- Na plakacie są tylko dwie oceny: IMDb i Rotten Tomatoes (pomidor), bez trzeciego źródła.
- Klucz TheIntroDB z ustawień idzie do API v4 i zasila pomijanie czołówki, skrótu, napisów i zapowiedzi.
- Okno startuje zmaksymalizowane, z paskiem zadań. Wyłączny pełny ekran włącza dopiero przycisk w prawym górnym rogu.
- Pole wyszukiwania i przycisk treści dziecięcych są na jednej wysokości.

## 1.0.0 - Pajdflix MVP (przygotowanie wydania)

- Odczyt i zapis cache polskich tytułów poza wątkiem UI; heartbeat i pomiary
  wolnych operacji interfejsu także w zwykłym wydaniu. Zarejestrowana przerwa
  przy starcie i dalszy odbiór: [STARTUP-DIAGNOSIS.md](STARTUP-DIAGNOSIS.md).

- Wybór Napisy/Lektor/Dubbing PL przy jakości i przycisku Obejrzyj,
  dostępne kombinacje źródeł, preferencja dubbingu dla animacji i lektora
  lub napisów dla zwykłych filmów, wyszarzony przycisk przy braku źródeł.
  Szczegóły i ograniczenia metadanych: [WYBOR-ZRODEL.md](WYBOR-ZRODEL.md).

- Automatyczny wybór filmu i przełączanie źródeł pomijają YouTube oraz wyniki
  wyraźnie opisane jako teledysk, nagranie audio lub oficjalny zwiastun.
  Takie źródła pozostają dostępne do ręcznego wyboru z opisem przyczyny.
  Samo muzyczne nazwisko, gatunek lub tytuł filmu nie powodują wykluczenia.

- Ujednolicona nazwa Pajdflix i wersja 1.0.0 aplikacji oraz instalatora Windows.
- Usunięta muzyka pierwszego uruchomienia i nieużywana biblioteka audio.
- Przełącznik treści dziecięcych w głównym menu, filtrowanie rodzinne oraz
  pierwszeństwo polskiego dubbingu i polskich napisów jako opcji awaryjnej.
- Natychmiastowe sprzątanie cache po zamknięciu odtwarzacza, autostart procesu
  sprzątającego, logi oraz ochrona aktywnego odtwarzania i własnych plików.
- Ręczna aktualizacja z instalatora; wyłączone sprawdzanie wydań upstream jako
  aktualizacji Pajdflix. Pakowanie odrzuca EXE z inną nazwą lub wersją.
- Stan odbioru i zaległe zadania: [MVP-1.0.0.md](MVP-1.0.0.md), [TODO.md](TODO.md).

Poniższe wersje 1.0.x należą do historii projektu bazowego i wcześniejszych prac,
nie stanowią numeracji wydań Pajdflix.

- Własne filmy z lokalnej biblioteki są wyłączone z usuwania po oglądaniu i po 30 minutach. Otwarcie własnego pliku usuwa stan poprzedniego torrenta; znaczniki sprzątania i pytanie o usunięcie dotyczą wyłącznie aktualnie odtwarzanego cache torrentów.

This file records notable changes to Stremio Native relative to the initial source snapshot.

## Następna kompilacja Pajdflix — nieopublikowane

- Domyślny SubSense skonfigurowany wyłącznie na polski i angielski (do 3 wersji na język). Instalacja wymaga działającego wyszukania i pobrania polskich napisów z rozpoznawalnymi znacznikami czasu, a istniejące konfiguracje użytkownika są zachowywane. Sprawdzono prawdziwe polskie napisy do „Obcego” (SRT, tt0078748) i „House” S01E02 (MicroDVD, tt0412142); niedostępny Napisy24 nie jest instalowany.
- Napisy z dodatków pobierane są tylko w językach PL/EN, z maksymalnie dwoma równoległymi pobraniami. ZIP z pojedynczym plikiem napisów jest czytany w pamięci z limitem rozmiaru, bez wypakowywania ścieżek z archiwum na dysk.
- Polskie znaki w napisach: pobrane napisy w Windows-1250, ISO-8859-2 lub UTF-16 są konwertowane do UTF-8, a wersje zepsute przez dostawcę (litery zamienione na „�”, np. „Zm?czony szukaniem napis?w”) są odrzucane, żeby odtwarzacz wybrał nieuszkodzoną wersję. mpv dla lokalnych plików spoza UTF-8 używa strony kodowej Windows-1250.

- Zamknięcie odtwarzacza nie wyłącza już pełnego ekranu; wyjście z pełnego ekranu maksymalizuje okno zamiast zmniejszać je do 1280×720. Stan ikony pełnego ekranu zgadza się z oknem (także po PiP).
- Odtwarzacz: osobny przycisk pełnego ekranu na dolnym pasku; przycisk skalowania ma własną ikonę i pokazuje komunikat „Rozmiar obrazu: Dopasuj/Przytnij/Rozciągnij”.
- Przycisk „Zobacz wszystko” w rzędach katalogu dopasowuje szerokość do tekstu.

- Skrypt `scripts/Build-Pajdflix.ps1` (oraz `Kompilacja-szybka.cmd` / `Kompilacja-pelna.cmd`): zamyka działający Pajdflix, kompiluje profil `local` albo `release`, weryfikuje EXE i odświeża skrót na pulpicie. Launcher skrótu uwzględnia też profil `local`.

- Pasek ładowania w odtwarzaczu pokazuje gotowość do startu, a nie procent pobrania całego pliku: rośnie płynnie od 0, przy łączeniu zatrzymuje się około 30%, w trakcie przygotowania około 85%, a wypełnienie bufora MPV dopycha go dalej. 100% oznacza pierwszą klatkę filmu — pasek dochodzi do końca i nakładka znika.

- Pusty stan źródeł na karcie tytułu: ikona i napisy mieszczą się w szufladzie, przycisk nie nachodzi na tekst. Dopóki dodatki jeszcze szukają, widać ładowanie zamiast „Nie ma dostępnych źródeł”.

- Aplikacja startuje w trybie pełnoekranowym. Nadal można wyjść skrótem i przyciskiem pełnego ekranu.

- Przy nieznanym kraju produkcji wybór źródła czeka na okno potwierdzenia. „Film nie jest z Polski — odtwórz” zwalnia dane źródło z wymogu VPN w bieżącej sesji aplikacji; Anuluj i Esc nie uruchamiają nowego pobierania. Potwierdzenie nie zmienia metadanych ani reguły wyłączonego seedowania.
- Pigułka „Oglądaj | 1080p”: ikona, napis i jakość są na środku swojej połówki (w pionie i poziomie). `SelectField` w tej pigułce wypełnia wysokość, a napisy w przyciskach mają `height: 100%`, żeby `vertical-alignment: center` naprawdę działało.

- Napis ładowania odtwarzacza („Łączenie ze źródłem…”, „Pobrano …”) jest wyśrodkowany nad paskiem, a nie dosunięty do lewej.

- Opcjonalne „Szybsze odtwarzanie podczas pobierania” w Ustawieniach → Streaming, domyślnie wyłączone. Włączenie używa tego samego strumienia do sprawdzenia początku pliku i dodatkowo pobiera indeks MKV/MP4 (Cues/moov), żeby odtwarzanie mogło ruszyć wcześniej. Wyłączone zostawia dotychczasowy tor pobierania bez zmian; DHT, polityka plików i skan początku pliku zostają.

- Codzienne budowanie: `cargo build --profile local --package stremio-native` (EXE w `target/local/`). Bez ThinLTO, bez strip, z incremental — zmiana UI nie linkuje całego programu przez pół godziny. `--release` zostaje na wydanie.

- Przy szybkiej zmianie filmu obowiązuje ostatni wybór: spóźnione odpowiedzi poprzednich żądań są odrzucane, a stara klatka wideo nie jest pokazywana podczas ładowania nowego źródła.
- Wstecz i Esc podczas ładowania anulują wejście do odtwarzacza. Zatrzymanie nie uruchamia kolejnego źródła, a spóźnione rozwiązywanie źródła i automatyczne ponowienia nie otwierają zamkniętego odtwarzacza. Esc przy ładowaniu działa także przy pozostałym fokusie pola tekstowego.
- Start torrentów czeka na zakończenie inicjalizacji pliku, a równoległe wznowienia tego samego źródła są synchronizowane. Cleaner cache chroni cały katalog aktywnego torrenta, również pliki częściowo pobrane. Błędy otwierania strumienia zapisują szczegółową przyczynę.
- Ikony i napisy w kontrolkach (przyciski, select, belka odtwarzacza, menu) są na środku tła. Glif skaluje się z rozmiarem kontrolki (`ControlIcon`), zamiast stać w pikselach u góry `HorizontalLayout`.
- Przycisk odtwarzania na karcie tytułu pokazuje „Oglądaj”, a nie angielskie „Watch” — `@tr` trafia w katalog „Watch Now” / „Oglądaj”.
- Pusty odtwarzacz z samym przyciskiem wstecz: nakładki (VPN, „Próbuję następne źródło…”, głośność, pomiń) nie liczą już pozycji od własnej szerokości, więc nie zapadają całego ekranu. Przy ładowaniu zostaje tytuł albo „Ładowanie…”, a logo P jest czytelniejsze.
- Polskie produkcje torrentowe odtwarzają się bez twardego wymogu VPN. Na karcie tytułu i w odtwarzaczu widać, że seedowanie jest wyłączone i że powinien być włączony VPN. Start i tak jest blokowany, jeśli upload albo seedowanie nie są wyłączone. Tytuły bez potwierdzonego kraju nadal wymagają Privado.
- Odtwarzacz, Ustawienia i ZIP diagnostyki pokazują, czy seedujemy: status, prędkość wysyłania i zliczone bajty payloadu PIECE. Ten build ma upload wyłączony na stałe; licznik ma zostać na 0 B. Plik `settings.json` z `seedingEnabled: true` jest poprawiany przy starcie.
- Pasek pobierania przy logo „P” jest niżej (nad belką sterowania), osobno od napisu „Pobrano …”, a sam napis jest bardziej przezroczysty. Do czasu statystyk pasek animuje oczekiwanie; zmiana źródła zeruje postęp.
- Strona główna pokazuje kolejno najwyżej oceniane horrory, thrillery, komedie i filmy kryminalne, a następnie aktualnie popularne seriale. Katalogi anime i kanałów TV są pomijane; „Kontynuuj oglądanie” znajduje się niżej.
- Strzałki góra/dół przewijają pionowo stronę główną; przytrzymanie klawisza kontynuuje przewijanie. Pola tekstowe, okna dialogowe i odtwarzacz zachowują własną obsługę klawiatury.
- Odtwarzacz pokazuje przyczynę odrzucenia podejrzanej nazwy pliku i zatrzymuje automatyczne przełączanie źródła. Można od razu wziąć kolejne źródło z tej samej jakości albo potwierdzić „Obejrzyj mimo to (niebezpieczne)”. Zgoda obejmuje wyłącznie aktualne źródło i wygasa po zmianie źródła, odcinka lub zamknięciu odtwarzacza. Nie omija kontroli ścieżek ani skanowania Defenderem.
- Ostrzeżenie o ukrytym programie w nazwie pliku nie obejmuje już `.COM` i `.SCR` w środku nazwy — to zwykle strona (`YTS.COM.mkv`) albo tag screenera, a nie plik `.com`/screensaver. Nadal blokowane są prawdziwe podwójne rozszerzenia w stylu `film.cmd.mkv` i `film.exe.mkv`.
- Przed odtworzeniem wideo torrentowego sprawdzany jest początek pliku (kilkadziesiąt bajtów). Blokowane są tylko pewne sygnatury programów i archiwów (PE/MZ, ELF, ZIP, RAR, 7z, skrypt, HTML/HTA). Nieznany kontener, MPEG-TS, AVI, MKV i MP4 przechodzą; napisy nie są skanowane. To samo overlay co przy podejrzanej nazwie: następne źródło albo oglądaj mimo to.
- Ranking Smart (przycisk Oglądaj) preferuje źródła, które wstają w trakcie pobierania: HTTP od razu, potem MKV/WebM i MP4/TS, a AVI, ISO i archiwa schodzą niżej. Nadal wygrywa 1080p i liczba seedów.
- Cache torrenta usuwa plik dopiero po 95% obejrzenia i jednym dniu od ostatniego odpalenia tego filmu albo odcinka. Ponowne odtworzenie przesuwa ten dzień; w paczce sezonu znika tylko ten odcinek.
- Po napisach końcowych torrent pyta, czy obejrzysz film/odcinek jeszcze raz. „Nie” pyta, czy usunąć plik z dysku od razu. „Tak” wraca do początku. Przy binge serialu pytanie jest pomijane.
- Dodatki do torrentów, takie jak opisy `.nfo`, obrazki i archiwa, są pomijane przy wyborze plików do odtwarzania.
- Ogólny błąd ładowania MPV nie jest już przedstawiany jako dowód obecności zbędnych plików w torrencie.
- Automatyczny wybór polskich napisów, z angielskimi jako językiem zapasowym, uwzględnia napisy dołączone z opóźnieniem i zachowuje ręczny wybór użytkownika.
- Napisy z dodatków są pobierane przez klienta HTTPS aplikacji i przekazywane do MPV jako pliki lokalne, z limitem rozmiaru oraz weryfikacją TLS.

## 1.0.6 - 2026-08-14

### Browsing, discovery, and metadata

- Added a hover trailer popup to Board, Discover, Library, and Search cards. After a configurable delay (1.2 seconds by default), it shows a muted live trailer, title metadata, genres, rating, poster, mute control, full-play action, and library toggle; a persistent bounded MPV worker stops and generation-cancels stale previews when the pointer leaves.
- Added cached Rotten Tomatoes, Metacritic, Letterboxd, AniList, and Kitsu rating badges to movie, series, and anime details, with stale-result rejection when navigation changes while requests are in flight.
- Added optional MDBList metadata enrichment with vault-backed API-key configuration, provider attribution, and score normalization across MDBList's aggregate and per-source rating formats.
- Improved media branding and playback context by refreshing cached logos on Details, Discover, and Player surfaces, preferring canonical library or metadata titles, and including episode names plus season/episode numbers in series player titles.
- Improved stream ranking and presentation by extracting missing seeder counts and file sizes from addon names and descriptions, using them for Smart, Smallest, and Seeders ordering, and displaying a consistent two-line stream summary.

### Addons and integrations

- Added a separate Stremio Addons directory tab using the public `api/v0` list and rising endpoints, with search, media-type, category, NSFW, and sort filters, deterministic pagination, trusted configuration links, and visible provider attribution.
- Added explicit Webhook endpoint, Telegram chat ID and bot-token fields, reveal/hide controls for secrets, and MDBList to the native integrations manager while keeping credentials in the operating-system vault.
- Added three automatic retries for transient addon catalog failures, covering transport errors and HTTP 408, 429, and 5xx responses with 250 ms, 500 ms, and 1 second backoff; catalog rows remain loading and show the existing error only after all four total attempts fail.

### Playback and audio

- Added Disabled, Omniphony 3D, Binaural HRTF, and 7.1 Virtual Surround audio modes with automatic capability checks, fallback reporting, persistent settings, and audio-track reselection after live mode changes.
- Added the full Omniphony spatial-audio control surface for speaker or headphone output, measured, synthetic, parametric, PRTF, and SOFA HRTFs, listener geometry, air absorption, early reflections, room dimensions, late reverb, OSC head tracking, live parameter updates, and recentering.
- Added runtime-selectable libmpv loading through `STREMIO_MPV_RUNTIME` or an adjacent Omniphony bundle, with API/symbol validation, liborender ABI probing, build identification, and safe fallback to the pinned linked runtime.
- Routed YouTube streams back through their watch URLs and configured MPV's `ytdl_hook` with the bundled `yt-dlp`, allowing adaptive video and audio renditions instead of the streaming server's low-resolution progressive redirect.
- Fixed passive seekbar hover so timeline previews load while moving the pointer without clicking or dragging.
- Improved timeline previews during heavy playback with hardware copy-back decoding when enabled, automatic software fallback, and one revision-cancellable retry for transient source, seek, or screenshot failures.
- Improved remappable player shortcuts with physical-key release tracking, repeat-while-held behavior for seeking, volume, subtitle, and speed adjustments, Space-key normalization, and tap-versus-hold temporary double-speed playback.

### Customization and desktop interface

- Added a live Theme Studio with searchable semantic color tokens, 14 presets, typography and layout controls, and previews for featured media, streams, player controls, library cards, form controls, and addons; color and preset changes are persisted and can be reset safely.
- Rebuilt the color editor with solid, linear-gradient, and radial-gradient modes, up to five editable stops, angle and reversal controls, alpha plus Hex/RGB/HSL entry, a Windows screen eyedropper, and persistent saved colors and gradients.
- Replaced the stock Windows tray menu with a themed, DPI-aware Slint popup that exposes window, Settings, logs, update, install, and quit actions, dismisses like a native menu, survives Explorer restarts, and remains backed by the standard native tray on other platforms.
- Refined onboarding, authentication, settings, profiles, integrations, and Downloads to use the expanded semantic theme and native form controls; profile creation now presents name, role, and optional PIN fields explicitly, while download actions reflect cancellable, resumable, and terminal states.

### Performance, reliability, and diagnostics

- Serialized application access to the shared Turso connection across complete queries, cursors, and transactions, eliminating `concurrent use forbidden` races across downloads, profiles, integrations, local-library, configuration, secure-settings, backup, and logging work.
- Added bounded database-lock recovery: Stremio identifies confirmed lock owners with Windows Restart Manager or `lsof`, prompts before terminating them, rechecks ownership before acting, and retries initialization without blocking async worker threads.
- Corrected shutdown WAL checkpoint handling by consuming the status row returned by `PRAGMA wal_checkpoint(TRUNCATE)` and reporting completed, busy, failed, or timed-out outcomes without racing active database work.
- Changed bundled stream-server playback to return `200 OK` or `206 Partial Content` without startup byte pre-reads or piece-readiness `503 Service Unavailable` responses; the response body now waits asynchronously for torrent pieces, while genuine reader-open failures return `500 Internal Server Error`.
- Optimized libtorrent 2.1.1 playback with one-shot sparse piece-priority updates, batched piece-presence snapshots, cached disk-read verification, cheaper status polling, deeper high-bandwidth request queues, an immediate peer-connection boost, and a larger disk write pipeline.
- Replaced unbounded debrid and metadata response maps with process-wide bounded Moka caches, shared provider HTTP clients, single-flight fetching, global request limits, response-size caps, credential-aware keys, and explicit invalidation after credential changes.
- Bounded the community-addon response to 4 MiB, its decoded page cache to 8 MiB, and the visible decoded-image working set to 64 MiB while preserving shared image buffers.
- Moved backup archive parsing, decompression, integrity hashing, and secret cryptography off async workers; reduced restore peak allocations with streaming verification and row ownership transfer, and required restore confirmation to match the previewed archive checksum.
- Replaced the unbounded sequential Core channel with a lossless 64-item FIFO on a dedicated small-stack worker, explicit producer backpressure, and direct-runtime fallback if the worker is unavailable.
- Recovered poisoned production details-view mutexes while retaining documented test and Core-runtime invariants.
- Corrected self-update repository and release-tag resolution, selected the newest stable release independently of API ordering, and removed stale staged installers before retrying a download.
- Added a Windows native exception handler that records the exception code, fault address, module, module offset, thread, and timestamp in `crash.log`, and retained Info-level release diagnostics for post-crash investigation.
- Enabled the in-process stream server and connector in the default application feature set, removing the separate server-process hop from standard builds while retaining the explicit feature boundary.

### Build and developer tooling

- Pinned the embedded stream-server dependency to the tested and pushed `f585ab6` revision in the canonical organization repository, replacing the temporary sibling checkout used for Windows integration testing.
- Upgraded the embedded server to libtorrent 2.1.1 and its ABI 100 APIs, including current torrent loading, file layout, peer endpoint, resume-data, magnet, disk-status, and disk-buffer ownership interfaces; Linux CI now builds the checksum-verified static release with matching header-only Boost.Asio configuration, and Windows uses the matching vcpkg overlay.
- Corrected Arch and Fedora runtime dependency names and made both package jobs install and validate their generated runtime dependency lists before producing artifacts.
- Added manual Windows and Linux libmpv runtime workflows that apply the Omniphony decoder/overlay patch and the AVX stack-alignment workaround, audit generated binaries for unsafe aligned vector spills, publish checksums, and upload runtime artifacts plus build logs.
- Switched Windows linking to `rust-lld` with the required static-ICU duplicate-symbol compatibility flags, and moved release builds from serial fat LTO to parallel ThinLTO with optimized build scripts for substantially shorter link and code-generation times.
- Added opt-in Hotpath profiling for application entry points, database and navigation operations, image/thumbnail work, channels, allocations, Tokio, and Reqwest while retaining Chrome traces in profiling builds.
- Updated the workspace dependency set, including Turso 0.7.2, Moka 0.12.16, async-trait 0.1.92, base64 0.23.1, Blake3 1.8.6, futures 0.3.34, HTTP 1.5.0, thiserror 2.0.20, `open` 5.4.1, and pkg-config 0.3.34.
- Integrated the pending dependency updates for rand 0.10.2, ChaCha20Poly1305 0.11.0, and windows-rs 0.62.2, including the rand 0.10 RNG-trait migration, and pinned the cargo-deb installer action to 2.85.4.
- Added the top-level GPL-3.0-only license and standardized author, maintainer, diagnostics, release-package, and Flatpak metadata on the current project identity and contact address.
- Refreshed the README with CI and release badges, v1.0.5 downloads, modern CPU/GPU requirements, the rewrite feedback notice, and an expanded current-feature overview; repository, issue, workflow, and package links now target the `stremio-native/stremio-native` organization repository.

## 1.0.5 - 2026-07-31

### Native player tools and recovery

- Added picture-in-picture using the existing Slint/Winit window, including compact always-on-top presentation, player controls, close interception, and restoration of the previous window state.
- Added A/B repeat markers and validation, episode-aware sleep timers, subtitle-inclusive PNG frame capture with reveal-in-folder support, and Auto, Passthrough, Tone Map, and Disabled HDR modes.
- Added independent primary and secondary subtitle selection with conflict prevention and secondary position/scale controls.
- Added embedded chapter projection and deterministic merging with TheIntroDB intro, recap, credits, and outro segments.
- Added generation-guarded playback recovery that retries the same failed source once, resumes VOD near the last stable position, returns live streams to the live edge, and never selects another stream automatically.
- Added an in-player stream picker that preserves the current media context, playback position, pause state, and subtitle preferences when changing source.
- Replaced fixed player-key dispatch with typed, remappable Winit hotkeys supporting modifiers, hold/release actions, reserved-combination checks, conflict feedback, and input-focus suppression.

### Profiles, credentials, and localization

- Added transactional schema migrations for local profiles, profile-scoped settings and Core storage, integrations, downloads, and local-media indexes, with a timestamped database backup before the first migration and legacy tables retained for rollback.
- Added Owner, Standard, and Kids profiles, Argon2id PIN hashing, failed-attempt throttling, parental decisions, startup profile selection, profile management, and live profile switching without restarting the process.
- Added a platform credential-store abstraction backed by Windows Credential Manager and Linux Secret Service, with no plaintext SQLite fallback.
- Moved Stremio authentication keys behind a vault sentinel during Core storage reads and writes, and added vault-backed storage for integration secrets and signed download sources.
- Added Fluent-based native localization resources for English, Portuguese, and Arabic, including English fallback, locale-aware formatting helpers, pluralization, and RTL layout signaling.

### Streams, debrid, and metadata

- Added deterministic offline stream parsing and Smart, Quality, Smallest, Seeders, and Original ranking modes with positive/negative score explanations and recoverable filtering for suspicious or fake results.
- Added typed Real-Debrid, AllDebrid, Premiumize, Debrid-Link, and TorBox integrations with vault-only credentials, connection/account checks, bounded availability requests, timeouts, and short-lived caching.
- Added incremental metadata-provider interfaces for TMDB, OMDb, Fanart.tv, RPDB, Kitsu, AniZip, and Trakt, with provider attribution and region-aware watch-provider enrichment that cannot block canonical Stremio metadata.
- Added a compatible community-addon adapter with trending/rating ordering, language and type filters, pagination, manifest URL validation, caching, and Owner-PIN gating for adult addons.
- Added Movies, Shows, Anime, and Kids navigation entries as native discovery views while retaining Stremio metadata as the canonical source.

### Downloads and local media

- Replaced browser-only download actions with a native, profile-scoped manager supporting queued, resolving, downloading, paused, completed, failed, and cancelled jobs.
- Added HTTP Range resume, `.part` recovery, atomic completion, two-job concurrency, bandwidth limits, vault-backed source data, restart recovery, collision-safe filenames, and subtitle sidecars.
- Added a Downloads room with pause, resume, retry, cancel, play, refresh, and reveal actions; completed media is never deleted implicitly.
- Added device-global local-library roots with recursive scanning and filesystem watching, filename/NFO movie and episode parsing, lightweight fingerprints, move/duplicate detection, external subtitle discovery, repair tools, and direct libmpv playback.

### Customization, backup, and operations

- Added versioned native theme and player-layout manifests with Side Rail, Top Bar, Minimal, and Classic presets, validated fonts/images, managed profile assets, mandatory player controls, safe import/export, and reset paths.
- Added logical backup and restore with manifest validation, restore preview, a safety backup before apply, default secret exclusion, and optional Argon2id/XChaCha20-Poly1305 encrypted secret export.
- Added vault-backed webhook and Telegram notification settings, regional and bandwidth controls, an opt-in connection speed test, and a redacted local diagnostic ZIP with a prefilled issue link.
- Added native profile, integrations, operations, hotkey-editor, Downloads, and local-library Slint surfaces while preserving the existing Stremio visual system.



## 1.0.4 - 2026-07-25

### Downloads
- **Windows**: [Installer](https://github.com/perpetus/stremio-native/releases/download/v1.0.4/StremioSetup-v1.0.4-x64.exe) | [Updater package](https://github.com/perpetus/stremio-native/releases/download/v1.0.4/stremio-native-v1.0.4-x86_64-pc-windows-msvc.zip)
- **Linux**: [Binary](https://github.com/perpetus/stremio-native/releases/download/v1.0.4/stremio-native-v1.0.4-x86_64-unknown-linux-gnu)
- **Debian / Ubuntu**: [DEB Package](https://github.com/perpetus/stremio-native/releases/download/v1.0.4/stremio-native_1.0.4-1_amd64.deb)
- **Arch Linux**: [Package](https://github.com/perpetus/stremio-native/releases/download/v1.0.4/stremio-native-1.0.4-1-x86_64.pkg.tar.zst)
- **Fedora**: [RPM Package](https://github.com/perpetus/stremio-native/releases/download/v1.0.4/stremio-native-1.0.4-1.fc44.x86_64.rpm)

### Reliable Windows self-updates
- Stages the downloaded installer first, hands it to the outer application lifecycle, and launches it only after the UI, playback engine, tray, and stream server have shut down.
- Enables Inno Setup logging and a force-close fallback for older clients that launch Setup before their shutdown completes.
- Moves fresh native installations to `%LOCALAPPDATA%\Programs\stremio-native`, avoiding collisions with the official Stremio installation while preserving the registered directory for upgrades.

### Native operating-system media controls
- Adds SMTC on Windows, MPRIS on Linux, and MediaRemote integration on macOS for metadata, playback status, play/pause, seeking, stop, and next-episode commands.
- Adds a Windows taskbar thumbnail play/pause control and taskbar playback progress, with a stable AppUserModelID for correct application naming and icon resolution.
- Holds an operating-system sleep inhibitor only while video is playing and releases it on pause, stop, player close, or process shutdown.

## 1.0.3 - 2026-07-24

### Browser-style smooth scrolling
- Retuned Slint's scroll physics to browser values across every scroll surface: a 100px wheel notch (was 60px), a 250ms cubic ease-out per notch (was a 180ms quadratic step), and a 1200px/s² fling deceleration (was 2000px/s²).
- Added a cubic ease-out simulation matching the Chromium impulse response, integrated incrementally so it composes with `ListView`'s mid-animation viewport corrections instead of fighting them.
- Kept touchpad gestures tracking the fingers 1:1 by applying the notch scale only to phaseless wheel steps.
- These live in `vendor/i-slint-core`; see `vendor/i-slint-core/PATCHES.md`.

### Runtime performance and responsiveness
- Reused Turso connections and in-process Axum routers, applied connection PRAGMAs once, and moved log retention work off the write path.
- Removed the fixed 4ms state-projection delay, reused Slint stream models, and reduced image decode allocations and disk-cache syscalls.
- Shared MPV track state across high-frequency updates, parsed track metadata in one pass, rendered video before Slint composition, and moved shader filesystem preparation off the UI thread.
- Shortened the stream-row highlight transition and stopped the player buffering timer when playback is idle.

### Maintenance and playback polish
- Updated the Rust dependency set, including Turso, Tokio, mlua, zip, and arboard.
- Restored player shortcut focus after automatic file transitions and improved native pointer visibility recovery.

## 1.0.2 - 2026-07-22

### Downloads
- **Windows**: [Installer](https://github.com/perpetus/stremio-native/releases/download/v1.0.2/StremioSetup-v1.0.2-x64.exe) | [Portable](https://github.com/perpetus/stremio-native/releases/download/v1.0.2/stremio-native-v1.0.2-x86_64-pc-windows-msvc.zip)
- **Linux**: [Binary](https://github.com/perpetus/stremio-native/releases/download/v1.0.2/stremio-native-v1.0.2-x86_64-unknown-linux-gnu)
- **Debian / Ubuntu**: [DEB Package](https://github.com/perpetus/stremio-native/releases/download/v1.0.2/stremio-native_1.0.2_amd64.deb)
- **Arch Linux**: [Package](https://github.com/perpetus/stremio-native/releases/download/v1.0.2/stremio-native-1.0.2-1-x86_64.pkg.tar.zst)
- **Fedora**: [RPM Package](https://github.com/perpetus/stremio-native/releases/download/v1.0.2/stremio-native-1.0.2-1.x86_64.rpm)

### Skia rendering and video upscalers
- Replaced the forced FemtoVG/GLES path with Slint's Skia OpenGL renderer and explicit native OpenGL context selection.
- Added typed OpenGL diagnostics and capability gating so Anime4K and FSR are enabled only on desktop OpenGL 3.3 or newer while ordinary playback remains available on older or embedded contexts.
- Made MPV shader configuration atomic, preserved Skia's OpenGL state across MPV callbacks, and exposed acknowledged shader availability and status throughout the player and onboarding UI.
- Added all six Anime4K modes plus AMD FSR with persistent preferences, download/readiness coordination, rejection handling, and safe context recreation.

### Native timeline thumbnail previews
- Replaced the process-per-hover thumbnail draft with a persistent secondary libmpv worker that requires no standalone `mpv.exe`, IPC socket, temporary image, or PNG decoder.
- Added prewarming, coalesced keyframe seeks, delayed exact refinement, stale-request protection, rotation handling, tightly packed RGBA readback, and a bounded 16 MiB exact-frame cache.
- Added aspect-preserving seekbar presentation, loading and timestamp states, immediate settings control, legacy preference migration, and graceful fallback for live, non-seekable, and audio-only sources.
- Added ThumbFast attribution and the referenced MPL 2.0 source notice.

### Onboarding and interface fixes
- Added the native onboarding flow and playback setup page, including upscaler capability status, hardware acceleration, seek duration, subtitle preferences, release highlights, and onboarding audio.
- Corrected renderer-dependent layout and hit testing across onboarding, media carousels, overlays, sliders, board cards, player controls, and settings.
- Reduced redundant image projections and strengthened stale UI update rejection during asynchronous navigation and playback changes.

### Windows build and packaging
- Kept release binaries at the x86-64-v3 baseline while linking native vcpkg libraries statically against the dynamic MSVC CRT expected by rust-skia.
- Added app-local VC143 runtime staging, dependency verification with `dumpbin`, and a SHA-256 runtime manifest so installer users do not need a separate redistributable installation.
- Increased MSVC PDB page size for the large stream-server debug DLL, preventing nondeterministic `LNK1318: LIMIT (12)` failures without discarding debug symbols.
- Updated GitHub Actions triplets, caches, artifact staging, and installer inputs for the static-library/dynamic-CRT configuration.

## 1.0.1 - 2026-07-19

### Downloads
- **Windows**: [Installer](https://github.com/perpetus/stremio-native/releases/download/v1.0.1/StremioSetup-v1.0.1-x64.exe) | [Portable](https://github.com/perpetus/stremio-native/releases/download/v1.0.1/stremio-native-v1.0.1-x86_64-pc-windows-msvc.zip)
- **Linux**: [Binary](https://github.com/perpetus/stremio-native/releases/download/v1.0.1/stremio-native-v1.0.1-x86_64-unknown-linux-gnu)
- **Debian / Ubuntu**: [DEB Package](https://github.com/perpetus/stremio-native/releases/download/v1.0.1/stremio-native_1.0.1_amd64.deb)
- **Arch Linux**: [Package](https://github.com/perpetus/stremio-native/releases/download/v1.0.1/stremio-native-1.0.1-1-x86_64.pkg.tar.zst)
- **Fedora**: [RPM Package](https://github.com/perpetus/stremio-native/releases/download/v1.0.1/stremio-native-1.0.1-1.x86_64.rpm)

### Packaging and Distribution
- Added **Flatpak** infrastructure including desktop entry, appstream metainfo, and a sandboxed Boost compilation module.
- Added **Debian (`.deb`)** package generation.
- Added **Arch Linux (`.pkg.tar.zst`)** package generation using `makepkg` (optimized to reuse the precompiled Linux binary).
- Added **Fedora (`.rpm`)** package generation using `rpmbuild`.

### Lazy Loading and UI Polish
- Integrated a lazy-loaded plugin system.
- Optimized catalog updates in `board.rs` and `search.rs` to use in-place updates, preventing scroll-snapping in ListView during lazy loading.
- Bumped application version to `1.0.1`.

## 1.0.0 - 2026-07-18

### Desktop lifecycle and startup

- Projects the persisted model for the active tab synchronously before starting network loads and performs tab-entry projection on Slint's UI thread, preventing an older queued snapshot from replacing newer Continue Watching, Calendar, Library, Discover, Addons, or Settings state.
- Runs Core sequential effects through a single FIFO executor instead of spawning them concurrently, so an older library/profile storage snapshot cannot commit after a newer snapshot and reappear after restart.
- Reloads only the bounded initial Board/Search catalog range when first-login profile hydration introduces addon catalogs that Core intentionally leaves unloaded, removing the former full-restart requirement.
- Invalidates Calendar's cached metadata requests only when its relevant library items or addon catalogs change; unchanged revisits reuse the ready schedule without a network reload.
- Uses Core's canonical storage-key constants at startup, retains a legacy `server_urls` read fallback, and maps the legacy JSON filename to the canonical `streaming_server_urls` database key.
- Shows the Slint client and starts its event loop before icon lookup, tray/update setup, database initialization, stream-server startup, storage hydration, Core construction, or MPV initialization; the responsive loading UI is now the first startup milestone and reports `shell_ready_ms` for cold-start profiling.
- Runs stream-server startup and all independent Core storage reads concurrently after configuration is available.
- Configures Turso WAL through its row-returning query path, batches the remaining pragmas and schema work, migrates legacy storage in one transaction, and defers log/image-table maintenance beyond the first-frame window.
- Initializes libmpv's shared OpenGL context from the first available render callback after deferred engine startup and requests that callback explicitly, fixing audio-only playback when Slint's one-time graphics-setup event occurred before MPV was ready.
- Queues network-backed external subtitles through libmpv's asynchronous command API and cancels outstanding subtitle requests before Stop, keeping the MPV actor free to process Player Back immediately while preserving ordered `loadfile`/`stop` semantics.
- Reprojects a matching ready Core details model immediately on every details entry path, preventing repeat visits to cached titles from waiting forever for a state event Core correctly omits.
- Keeps details-page Back navigation available during genuine metadata loading so a failed or slow request cannot trap the client on its skeleton state.
- Removes the tray component by ownership during post-event-loop shutdown instead of changing its finalized visibility property, preventing Slint's `Constant property being changed` panic on quit.
- Adds a native system tray with GUI-relevant actions for opening Stremio, Settings, logs, update checks, installation, and quit; closing the window now respects the quit-on-close setting and otherwise hides to the tray.
- Queues tray-driven show/navigation operations onto Slint's event loop to avoid re-entrant Winit window borrows.
- Adds single-instance activation plus official `stremio:` and `magnet:` deep-link forwarding, with commands queued until Core and playback are ready.
- Keeps the latest Discord activity pending while IPC is unavailable, retries connection with a bounded 2-to-30-second backoff, and treats media/pause/resume activity changes as reconnect opportunities without blocking the UI.

### Native shell and UI polish

- Uses the official desktop card interaction split: one Discover click selects and loads the metadata preview, a double-click opens full details, and Library retains its one-click details route through the same shared card primitive.
- Uses the stream-server's exact `icon_48.png` and `app.ico` assets for the tray, Slint window, taskbar, executable resources, and Windows installer.
- Applies the official shell's `#15122b` Windows caption color with white caption text while keeping the operating system's native title-bar controls.
- Centers the Stremio navigation mark against the same fixed rail and header tokens used by the sidebar icons at every responsive UI scale.
- Vertically centers the details stream-row play button in a full-height action slot, including rows whose descriptions wrap.
- Adds localized tray/update strings, a web-style language selector, application/build/shell versions in their official Settings positions, and shell version `1.0.0`.
- Adds an official-style update notification and installer flow backed by GitHub releases through `self_update`.

### Playback dependency and release system

- Replaces the tracked static MPV SDK with the pinned optimized x86-64-v3 `libmpv-2.dll` and COFF import library from the trusted shinchiro GitHub release.
- Compiles Windows and Linux x64 Rust release code for the reproducible `x86-64-v3` CPU baseline, while the local Windows vcpkg graph uses a distinct `x64-windows-v4-static-release` triplet with `/arch:AVX512`. The separation prevents v3/v4 cache reuse and avoids runner-specific `target-cpu=native` output.
- Downloads, extracts, SHA-256 verifies, caches, links, and deploys the DLL and pinned licenses directly from the Rust build script; Cargo builds no longer require PowerShell, 7-Zip, or repository-stored media binaries.
- Resolves dynamic libmpv through `pkg-config` on Linux, with `STREMIO_MPV_DIR` retained as an explicit local SDK override.
- Pins the current Core head plus its `flate2` compatibility correction from `perpetus/stremio-core`, and pins the lifecycle-fixed stream-server revision through remote Git dependencies, so clean CI checkouts do not rely on sibling repositories.
- Disables stream-server's standalone Windows EXE resource table only when it is embedded, preventing duplicate `VERSIONINFO`/icon resources while preserving the GUI executable's own `1.0.0` metadata.
- Preserves only OpenGL state supported by the active context and uses an ES2-compatible RGBA render target, preventing ES3-only libmpv sharing operations from leaking `GL_INVALID_ENUM` into Slint/FemtoVG on Windows.
- Adds clean Windows and Linux release jobs. The Windows job also produces the Inno Setup installer and GitHub updater archive.
- Provisions the optimized static libtorrent 2.0.13 dependency on clean Windows runners through stream-server's pinned vcpkg baseline, overlay, triplet, and GitHub Actions cache.
- Publishes tagged `v*` builds automatically after both platforms pass, with updater-compatible assets, the Linux binary, SHA-256 checksums, direct download links, the matching detailed changelog section, categorized commit links, and a full comparison link.

### Resource baseline

- The settled `1.0.0` process measured 358.6 MB private working set and 0.19% five-second CPU, 455.8 MB (56.0%) below the retained 814.4 MB official Stremio WebView2 baseline.

## Earlier implementation baseline - 2026-07-16

### Highlights

- Reworked the desktop shell and all primary pages around a reusable Slint component system aligned with the official Stremio interaction model.
- Restored end-to-end libmpv playback with direct OpenGL texture composition, full player controls, deterministic first-frame handling, and event coalescing.
- Added typed navigation, global search, Discord Rich Presence, TheIntroDB skip segments, centralized Turso storage, and Windows media-key handling.
- Reduced retained image memory and redundant model/UI work; the latest settled native build measured 406.7 MB in Task Manager versus the retained 814.4 MB official Stremio baseline.

### Application shell and navigation

- Added a typed `NavigationController` with explicit routes for tabs, search, metadata details, addon details, and the player.
- Added back and forward history, route revisions, discover-preview selection, and stale-request rejection so late asynchronous responses cannot overwrite newer navigation.
- Centralized projection of active tab, details, addon dialog, and player visibility into `MainWindow`.
- Reworked the sidebar and top navigation with official Stremio assets, expandable labels, search, profile controls, and window actions.
- Added global keyboard shortcuts plus Windows media-key handling for play, pause, and next episode.
- Added pause-on-occlusion behavior when the corresponding player preference is enabled.

### Slint UI and design system

- Expanded the theme from a small palette into semantic tokens for backgrounds, modal and drawer surfaces, controls, overlays, dividers, scrims, status colors, focus, title bar, muted text, and skeleton states.
- Added reusable action groups, buttons, checkboxes, radio buttons, number and color inputs, text/search inputs, selects, sliders, overlays, horizontal navigation and scrolling, shortcuts, transitions, fallbacks, feedback states, loading placeholders, media carousels, metadata rows, metadata previews, and share prompts.
- Rebuilt Board, Discover, Library, Calendar, Addons, Details, Search, Auth, Settings, and Player pages to use the shared component system.
- Added loading, empty, error, placeholder, context-menu, modal, bottom-sheet, and drawer states across the main routes.
- Added Continue Watching projection alongside board catalogs without hiding it during catalog refreshes.
- Added Discover split-preview navigation, metadata actions, genre/catalog filters, and grid presentation.
- Added global search suggestions and a dedicated results route.
- Added addon source/type filters, installed/community grouping, add-addon flow, details, configuration state, and install/uninstall actions.
- Added calendar item projection and isolated calendar navigation into metadata details.

### Playback and libmpv

- Reconnected Stremio Core stream selection to the statically linked libmpv runtime and Slint's shared OpenGL render path.
- Passes resume position directly through MPV's per-file `start=` option, removing the delayed second exact seek after `file-loaded`.
- Distinguishes render-context initialization from a real decoded frame and reveals video only after the first actual MPV render update.
- Keeps cache buffering separate from initial loading so decoded video is not covered by artwork during later buffering.
- Corrected Windows borrowed-texture orientation with `MPV_RENDER_PARAM_FLIP_Y = 0` and retained aspect-preserving presentation.
- Added a coalescing playback-event inbox that replaces adjacent high-frequency state snapshots without reordering control events.
- Added a UI projection cache and scheduler so only changed playback properties are sent to Slint and at most one state update is queued at a time.
- Added playback, pause, seek, short-seek, volume, mute, fullscreen, speed, audio-track, subtitle-track, subtitle-language, episode, scale, and stream callbacks.
- Added buffered progress, playback statistics, track metadata, stream metadata, player error state, episode drawer, and auto-hiding controls.
- Added first-frame and load timing diagnostics for future playback profiling.
- Added tests for playback event coalescing and orderly inbox shutdown.

### Discord and skip segments

- Added an isolated Discord Rich Presence worker with connect, disconnect, set activity, clear activity, artwork, and playback timestamp support.
- Added configurable Discord activity projection from the current media and playback state.
- Added TheIntroDB v3 segment retrieval for intros, recaps, credits, and previews, with request timeouts and optional bearer authentication.
- Added configurable segment types and context-sensitive skip buttons in the player.
- Added boundary tests for active skip-segment selection.

### Storage and configuration

- Centralized application and Stremio Core storage on a shared Turso database installed through `core-env`.
- Added WAL, normal synchronous mode, memory temp storage, and a bounded SQLite page cache for the local database.
- Added `core_storage`, settings, and logs schemas plus batch setting reads/writes and log pruning.
- Added migration of legacy JSON storage buckets into Turso and migration of `config.json` into the database with a `.bak` handoff.
- Removed the obsolete database-backed image BLOB cache in favor of the bounded memory/filesystem image pipeline.
- Added versioned application configuration and migration of the generated legacy palette while preserving user-customized themes.
- Added configuration for TheIntroDB credentials and per-segment visibility.
- Merges both `library_recent` and `library` storage buckets during startup to preserve recent and long-term library state.

### Performance and resource use

- Registered MiMalloc as the global allocator.
- Reduced the base decoded-image cache from 256 MiB to 32 MiB and added a separate required-image working set with a 60-second idle expiry.
- Added bounded image-fetch workers with independent network, disk-read, and decode concurrency limits.
- Batches image refreshes onto the Slint event loop and safely rearms refresh delivery when new URLs arrive during a pending update.
- Added stable fingerprints for catalogs, profiles, details, calendar, search, addons, and stream lists to skip unchanged model projections.
- Patches cached images into existing Slint models rather than rebuilding entire page models for every image completion.
- Coalesces high-frequency MPV state and redraw work before it reaches the UI thread.
- Avoids rewriting generated icon fonts and Slint font imports when their contents have not changed.
- Loads independent storage buckets concurrently and keeps blocking stream-server startup off the asynchronous executor.
- Added scoped profiling modes for UI, I/O, playback, and full traces in debug builds.
- Compiles tracing out of release builds to minimize production profiling overhead.

### Reliability and diagnostics

- Added a synchronous panic-log fallback with captured backtraces for failures that occur before the non-blocking logger drains.
- Handles poisoned synchronization primitives through explicit recovery instead of panicking in the UI and playback bridges.
- Added navigation tests for invalid tabs, player/details back behavior, rapid metadata navigation, search history, forward history, and addon-route scoping.
- Added configuration migration tests and image-cache budget tests.
- Preserves the Windows GUI subsystem in release builds so launching the application does not open a console window.

### Dependencies and build

- Added `discord-rich-presence`, MiMalloc, and the Slint Winit 0.30 integration required for native media-key events.
- Uses the workspace Turso dependency with default features disabled, reducing the dependency graph and avoiding unwanted default integrations.
- Updated `Cargo.lock` to the dependency closure used by the current successful release build.
- Release build command: `cargo build --release --package stremio-native`.

### Known limitations

- The bundled static libmpv SDK and `playback-mpv/build.rs` currently support only `x86_64-pc-windows-msvc`.
- UI parity work still benefits from manual visual validation at multiple window sizes and DPI scales.
- Playback, subtitle/audio menu behavior, and real streaming should be smoke-tested with live media after each renderer or player change.
- The player buffering pulse timer is not yet gated by player-page visibility; the measured minimized CPU use is low, but a dedicated redraw trace is still recommended.
- Standalone Slint preview files, runtime preview JSON, and captured QA screenshots are development artifacts and are intentionally not part of the release-build commit.
