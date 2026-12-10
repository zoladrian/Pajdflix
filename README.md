# Pajdflix

**Wybierasz tytuł. Po chwili oglądasz. Po polsku.**

Pajdflix to domowe kino na komputer i telefon, które robi za Ciebie całą nudną robotę. Nie przekopujesz list wydań, nie zgadujesz, który plik ma lektora, i nie walczysz z krzakami w napisach. Klikasz **Oglądaj** — aplikacja sama wybiera sensowną jakość, stawia na polski dubbing, lektora albo napisy i odpala film, gdy tylko da się go płynnie wystartować.

[**Pobierz na Windows**](https://github.com/zoladrian/Pajdflix/releases/download/v1.3.0/PajdflixSetup-v1.3.0-x64.exe) · [**Pobierz na Androida**](https://github.com/zoladrian/Pajdflix/releases/download/android-v1.3.0/Pajdflix-android-1.3.0.apk) · [Wszystkie wydania](https://github.com/zoladrian/Pajdflix/releases)

## Dlaczego Pajdflix

- **Jeden przycisk zamiast dziesięciu decyzji.** „Oglądaj” wybiera wersję językową i jakość (domyślnie 1080p), odrzuca zwiastuny, próbki i podejrzane pliki, a gdy źródło stoi — przełącza się na kolejne, zanim zdążysz się zniecierpliwić.
- **Polski na pierwszym miejscu.** Dubbing, lektor albo napisy PL według Twojej preferencji. Dla bajek domyślnie dubbing, dla reszty lektor lub napisy. Bez pasującej polskiej wersji przycisk jest wyszarzony, zamiast udawać, że coś znalazł.
- **Napisy, które da się czytać.** Pliki w Windows-1250, ISO-8859-2 i UTF-16 są zamieniane na UTF-8, a wersje z już zniszczonymi literami są pomijane. Ą, ę i ż zostają na swoim miejscu.
- **Start w kilka sekund.** Film rusza, kiedy tylko ma pierwszą klatkę, a reszta dociąga się w tle. Pasek ładowania pokazuje realną gotowość do startu, a nie procent całego pliku.
- **Seriale bez klikania.** Pomijanie czołówki i napisów końcowych (TheIntroDB), następny odcinek pod koniec seansu i tytuł, który zawsze zgadza się z tym, co faktycznie leci.
- **Spokój na dysku i w sieci.** Seedowanie jest wyłączone na stałe, a licznik wysłanych danych widać w odtwarzaczu. Obejrzany cache sam znika po seansie, a Twoich własnych plików aplikacja nie rusza.
- **Bezpieczne pliki.** Zanim cokolwiek się odtworzy, Pajdflix sprawdza nazwę i początek pliku. Programy, archiwa i skrypty przebrane za film nie startują.
- **Tryb dla dzieci.** Jeden przełącznik filtruje katalog do treści rodzinnych i stawia na polski dubbing.

## Na komputerze

Natywna aplikacja na Windows napisana w Rust, z wbudowanym serwerem strumieni — bez przeglądarki w okienku i bez osobnych procesów w tle.

- Pełny ekran od pierwszej sekundy, odtwarzacz mpv ze ścieżkami audio, napisami i skalowaniem kadru.
- Strona główna z najlepiej ocenianymi horrorami, thrillerami, komediami i kryminałami oraz popularnymi serialami. Po najechaniu na plakat leci wyciszony zwiastun.
- Oceny IMDb, Rotten Tomatoes, Metacritic i Letterboxd przy tytule.
- Opcjonalne filtry obrazu Anime4K i FSR oraz tryby dźwięku przestrzennego na słuchawkach.
- Biblioteka i postęp oglądania zapisywane lokalnie, bez zakładania konta.

## Na telefonie

Ta sama filozofia w kieszeni: wybierasz tytuł, reszta dzieje się sama.

- **Odtwarzacz jak w YouTube.** Podwójne stuknięcie przewija o 10 sekund, przesuwanie po ekranie zmienia jasność, głośność i pozycję w filmie, przytrzymanie przyspiesza do 2×, a blokada chroni przed przypadkowym dotknięciem.
- **Właściwy plik, właściwy odcinek.** Aplikacja odrzuca pliki wyraźnie krótsze od filmu i przy serialach uznaje tylko jednoznacznie oznaczony odcinek.
- **Pływające okienko i oglądanie w pionie.** Film może grać w rogu ekranu, kiedy odpisujesz na wiadomość.
- **Kontynuuj tam, gdzie skończyłeś.** Ostatnio oglądane tytuły są na wierzchu, a działające źródła są zapamiętywane na kolejny raz.

## Instalacja

### Windows

Windows 10 lub 11, 64-bit, procesor z obsługą AVX2 (praktycznie każdy komputer z ostatnich lat) i sterownik grafiki z OpenGL.

1. Pobierz [`PajdflixSetup-v1.3.0-x64.exe`](https://github.com/zoladrian/Pajdflix/releases/download/v1.3.0/PajdflixSetup-v1.3.0-x64.exe).
2. Uruchom instalator. Instalacja jest dla bieżącego użytkownika i nie wymaga uprawnień administratora.
3. Jeśli chcesz, zaznacz skrót na pulpicie i od razu uruchom Pajdflix.

Program trafia do `%LOCALAPPDATA%\Programs\stremio-native`, a biblioteka, cache i logi do `%LOCALAPPDATA%\stremio-native`. Aktualizacja to uruchomienie nowszego instalatora — Twoja biblioteka zostaje. Deinstalacja jest w Ustawieniach Windows, pod nazwą Pajdflix.

### Android

Android 8.0 lub nowszy, telefon z procesorem ARM64.

1. Pobierz [`Pajdflix-android-1.3.0.apk`](https://github.com/zoladrian/Pajdflix/releases/download/android-v1.3.0/Pajdflix-android-1.3.0.apk) na telefonie.
2. Zezwól przeglądarce lub menedżerowi plików na instalowanie aplikacji z nieznanych źródeł.
3. Otwórz plik i zainstaluj. Aktualizacja z poprzedniej wersji zachowuje Twoje dane.

## Pajdflix a Stremio

Pajdflix wyrósł ze społecznościowego [Stremio Native](https://github.com/stremio-native/stremio-native) i mówi tym samym protokołem dodatków. Jest jednak zbudowany pod polskiego widza i jeden cel: jak najszybciej od tytułu do seansu.

| | Stremio | Pajdflix |
|---|---|---|
| Okno | strona w osłonie desktopowej | natywny interfejs |
| Serwer strumieni | osobny proces Node.js | wbudowany, w tym samym programie |
| Język | wiele, interfejs webowy | polski od pierwszej sekundy |
| Wybór źródła | ręczny, z listy | automatyczny, z polską wersją na pierwszym miejscu |
| Seedowanie | zależy od ustawień | wyłączone na stałe |
| Polskie napisy | jak je odda dodatek | naprawiane kodowanie |
| Konto | synchronizacja w chmurze Stremio | biblioteka lokalna, bez konta |

Dodatki z protokołu Stremio, takie jak Cinemeta, Torrentio czy dodatki z napisami, to osobne usługi. Pajdflix ich nie zawiera i nie utrzymuje. Pajdflix nie jest aplikacją SmartCode ani oficjalnym Stremio.

## Kod źródłowy

- `stremio-native/` — aplikacja na Windows (Rust, Slint, mpv).
- `stream-server/` — wbudowany serwer strumieni, wspólny dla Windowsa i Androida.
- `Pajdflix-android/` — aplikacja na Androida (Kotlin, Jetpack Compose, Media3) z modułem rankingu źródeł w Rust.

## Licencja

Pajdflix jest wolnym oprogramowaniem na **GNU GPL w wersji 3**. Możesz go używać, zmieniać i rozdawać, także pod inną nazwą, pod warunkiem że odbiorca dostaje tę samą licencję i dostęp do źródeł dokładnie tej wersji. Źródła wydania są w tym repozytorium.

Nie wolno zamknąć tej całości ani ogłosić jej własnością jednej osoby. Kod Stremio Native należy do jego autorów. Zmiany Pajdflix są dokładane na tej samej licencji.

Szczegóły i licencje części składowych są w [NOTICE.md](NOTICE.md).

Nazwa i znak Stremio należą do SmartCode Ltd. Pajdflix nie jest przez nich prowadzony, sponsorowany ani zatwierdzony.
