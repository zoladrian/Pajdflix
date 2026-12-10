# Konsolowy tester źródeł Pajdflix

Tester pobiera kolejkę dla filmów i odcinków z zadanych dodatków lub z zapisanego JSON-u. Używa wspólnego rankingu Rust, sond 1+3, odczytu początkowego i końcowego oraz polityki przełączania Pajdflix. Zapisuje po jednym wierszu CSV na próbę i opróżnia bufor pliku po każdym wierszu.

Uruchom z katalogu `Pajdflix/stream-server`:

```powershell
cargo build --locked -p pajdflix-source-lab
.\target\debug\pajdflix-source-lab.exe --suite .\source-lab\suite.example.json --csv .\wynik-1.csv
```

Po zbudowaniu plik EXE działa samodzielnie. Wskaż nową nazwę pliku CSV dla każdego przebiegu. Ścieżki do zestawu i wyniku są względem bieżącego katalogu.

- `--rank-only` pokazuje pełną kolejkę bez łączenia się z peerami. Dodatki wciąż pobierane są przez HTTP, jeśli przypadek korzysta z dodatków.
- `--rank-only --save-suite lista.json` zapisuje otrzymane odpowiedzi dodatków jako wejście dla obu wariantów. Jeśli dla danego tytułu zawiodły wszystkie dodatki, jego wynik zostaje w CSV. Tester zwraca błąd, gdy brakuje odpowiedzi dla całego zestawu.
- `--without-previews` wyłącza trzy sondy alternatyw. Użyj tego samego zestawu do porównania.
- `--preview-count N` ustawia liczbę sond od 0 do 3.
- `--diverse-previews` rezerwuje ostatnią sondę dla innego dostawcy, jeżeli wszystkie wybrane sondy pochodzą od dostawcy głównej próby. Zachowuje wcześniejsze miejsca i regułę jakości. CSV zapisuje planowany skład sond w `planowane_sondy`.
- `--stream-preview-results` udostępnia każdy zakończony wynik od razu podczas trwania pozostałych sond.
- `--refill-preview-slots` udostępnia wyniki na bieżąco i po nieudanej sondzie może uruchomić jedną dodatkową z kolejki. Obowiązuje dotychczasowy limit równoległych sond. CSV wskazuje dodatkowe źródło i maksymalny rozmiar puli.
- `--ranking smart|seeders|smallest` porównuje ranking standardowy, kolejność według deklarowanych seederów i kolejność według rozmiaru. Ustaw tę samą jakość i wersję w zestawie, aby wyniki dotyczyły kolejności prób w tej grupie.
- `--all` kontynuuje pomiar po pierwszej udanej próbie. Domyślnie pierwsze dostępne próbki kończą sprawdzanie danego tytułu.
- `--max-attempts N` ustala opcjonalny limit prób na tytuł w tym przebiegu.
- `--retry-payload` po wyczerpaniu kolejki wraca raz do pierwszego źródła, które dało dane wideo, jeśli żadna próba się nie udała. Porównaj przebieg z tą opcją i bez niej na tym samym zapisanym zestawie. CSV oznacza dodatkową próbę w `ponowienie_po_danych`. Limit `--max-attempts` obejmuje też ponowienie.
- `--metadata-switch-ms N` włącza wcześniejsze przełączenie przy braku metadanych głównego źródła i świeżym potwierdzeniu danych alternatywy. Wariant porównawczy pomija tę opcję.
- `--metadata-switch-ms 15000 --handoff-timeout-ms 4000` sprawdza jedno zapasowe źródło w osobnym odczycie obu próbek. Główna próba nadal pracuje. Gdy główne źródło wygra, zapasowa próba jest anulowana. Po nieudanym potwierdzeniu wcześniejsza sonda traci pierwszeństwo w kolejce, a źródło może jeszcze dostać zwykłą próbę.
- `--metadata-switch-ms 22000 --handoff-timeout-ms 4000 --confirm-at-zero-payload` dopuszcza potwierdzenie zapasu w 1080p, gdy główne wydanie ma już metadane i wciąż 0 B odczytanych danych. Pierwsze dane głównego wydania kończą potwierdzanie zapasu. Brak zapasu pozostawia limit głównej próby na 35 s.
- `--handoff-candidates 2` może sprawdzić po pierwszym zapasowym następne z udaną i aktualną sondą. Próby potwierdzenia odbywają się kolejno. Dodatkowa próba mieści się w czasie pozostałym do 25 s głównej próby. Jej niepowodzenie zachowuje kolejność zwykłego przełączania.
- `--stall-ms N` ustawia czas zastoju liczony od zgłoszenia żądania brakującego zakresu. Ta sama wartość wyznacza okno ważności postępu odczytu.
- `--observe-source-ms N --without-previews --max-attempts 1` obserwuje jedno źródło przez podany czas albo do odczytu próbek. Pozwala wykryć źródła, które ruszają po zwykłym limicie próby.

Powtarzalny test lokalny uruchom poleceniem `python .\source-lab\benchmark-startup.py --exe .\target\debug\pajdflix-source-lab.exe --output .\wyniki-A-B`. Skrypt zapisuje CSV prób i sesji. Opcja `--repetitions 2` powtarza scenariusze w odwróconej kolejności wariantów.

Scenariusz `--scenario zapasowe-znika-po-sondzie` porównuje bazę oraz progi 15 i 20 s, gdy główne źródło odpowiada po 17 s, a peer zapasowego przestaje przyjmować nowe połączenia po 8 s. Sprawdza, czy potwierdzenie odczytu z sondy wystarcza do bezpiecznego przełączenia.

Z opcją `--suite zestaw.json` skrypt zapisuje listę źródeł i porównuje dla każdego tytułu politykę bazową oraz próg 15 s z limitem jednego i dwóch potwierdzeń. Warianty używają tej samej zapisanej listy. Kolejność zmienia się co tytuł i odwraca przy kolejnym powtórzeniu. Każdy wariant uruchamia świeży proces konsoli z własnym cache. Do porównania dwóch wersji wybierz `--variant bazowy --variant dwa-potwierdzenia`.

## Zestaw

Każdy wpis `cases` ma `id`, `kind`, `name` oraz opcjonalne `quality` i `version`. Film ma identyfikator `tt…` i typ `movie`, a odcinek używa formatu `tt…:sezon:odcinek` i typu `series`. W polu `version` można ustawić `Napisy`, `Lektor` albo `Dubbing`. Jeśli chcesz odtwarzać identyczną kolejkę w kolejnych pomiarach, ustaw pole `streams` w danym przypadku. Przyjmuje ono elementy tablicy `streams` z odpowiedzi dodatku. Opcjonalne pole `provider` zachowuje nazwę dostawcy. Przy odcinkach możesz podać indeks pliku `fileIdx`.

Tester sprawdza odcinek w nazwie pliku odczytanej z metadanych torrenta. Może poprawić błędny lub pominięty `fileIdx`, jeśli w paczce jest dokładnie jeden pasujący plik. Pola `episode_air_date` (liczba w formacie RRRRMMDD) i `absolute_episode` służą do testowania daty emisji lub numeracji absolutnej, kiedy znane jest jednoznaczne mapowanie na żądany odcinek.

## Interpretacja

Wiersz zawiera rozmiar, ranking, deklarowane seedery, numer próby, czas wyszukania listy, czas do metadanych i próbek z obu końców pliku oraz wyniki sond. Czasy prób są w milisekundach. Puste pole oznacza brak pomiaru. Czas próbki oznacza moment, w którym całe żądane 16 KiB zostało odebrane, lub cały zakres przy krótszym pliku.

Pola z końcówką `_od_poczatku_ms` odnoszą się do rozpoczęcia przypadku testowego, przed pobraniem listy źródeł. Zapis obejmuje chwile gotowości sond, zakończenia próby i otwarcia kolejnego źródła po sprawdzeniu dysku. Jeśli główne źródło zakończy się przed sondami, CSV obejmuje wyniki sond, które tester odebrał przed zakończeniem próby.

Wariant z potwierdzeniem zapisuje ostatni wynik w zwykłych kolumnach, a wszystkie potwierdzenia wraz z budżetem i wynikiem w `potwierdzenia_json`. `zrodlo_wygrywajace` wskazuje źródło, z którego uzyskano próbki. Liczniki głównych prób i potwierdzeń są dostępne osobno w CSV sesji.

## Zasady porównywania wersji

### Stan początkowy

- **Zimny start.** Każda próba zaczyna się w nowym procesie z odtworzonego profilu testowego o tych samych ustawieniach. Profil nie zawiera historii tytułu, zapamiętanego źródła ani pozycji wznowienia. Katalog danych i stanu pobierania jest pusty. Zapisujemy stan cache'u list źródeł i napisów osobno. Dane zwykłego użytkownika pozostają poza profilem testowym.
- **Ponowne odtworzenie i kolejny odcinek.** To osobne serie. Przed każdą próbą przygotowujemy taki sam stan w obu wersjach. Przy ponownym odtworzeniu zapisujemy, czy zostało zapamiętane źródło, czy poprzednie dane zostały usunięte i czy start jest od początku. Analogicznie zapisujemy historię oglądania poprzedniego odcinka i ewentualne dane wspólnej paczki.
- **Stan nieustalony.** Zwykłe logi z oglądania służą do diagnozowania konkretnych sesji. Jeśli nie da się potwierdzić stanu katalogu lub profilu, sesja dostaje etykietę stanu nieustalonego. Samo `preferred_hit=false` mówi o preferowanym źródle. Sprawdzenie danych pobierania i cache'u robimy osobno.

Każdy przypadek `source-lab` ma oddzielny tymczasowy katalog danych i nowy silnik, także w trybie wielu przypadków. Skrypty A/B uruchamiają dodatkowo każdy wariant w osobnym procesie, sprzątają jego katalog tymczasowy także po limicie procesu i resetują kontrolowane źródło przed próbą lokalną. Pole `stan_startu=zimny_tester` dotyczy konsoli.

### Przebieg serii

1. Zapisujemy zestaw filmów i konkretnych odcinków przed pomiarem. Dobieramy popularne i słabo dostępne tytuły oraz odcinki z różnych sezonów i seriali. Uwzględniamy paczki sezonów i podobne nazwy odcinków. Powtórzenia tego samego tytułu oraz odcinki korzystające ze wspólnej paczki oznaczamy w raporcie.
2. Na każdej platformie obie wersje dostają ten sam film lub odcinek, te same ustawienia jakości, języka i źródeł oraz krótki odstęp między próbami. Kolejność bazowa → nowa i nowa → bazowa rozkładamy na tytuły możliwie po równo. Zapisujemy identyfikatory buildów i polityki dobierania, urządzenie, sieć, VPN, wolne miejsce i kolejność. Próby na tej samej sieci prowadzimy pojedynczo. Próby pod obciążeniem stanowią odrębną serię.
3. Gdy porównujemy ranking, zamrażamy pulę kandydatów i pozwalamy obu wersjom samodzielnie ustawić kolejność. Gdy porównujemy czekanie lub przełączanie, podajemy obu wersjom także tę samą kolejkę. W osobnej serii z żywymi dodatkami mierzymy odkrywanie źródeł, zapisując zwróconą pulę i błędy dodatków dla każdej próby. Zamrożona lista wyrównuje wejście do rankingu. Dostępność peerów nadal może się zmieniać.
4. Lokalnie sterowany tester służy do sprawdzania konkretnych mechanizmów, na przykład źródła, które rusza późno, albo kilku gotowych zamienników naraz. W aplikacji osobno weryfikujemy pełną ścieżkę od kliknięcia do odtwarzania na Windowsie i Androidzie. W regresji przewijania wykonujemy ten sam skok lub pominięcie czołówki po tym samym czasie od startu i zapisujemy czas do wznowienia obrazu, buforowanie oraz ewentualną zmianę źródła.

### Wynik próby

Do pomiaru pierwszej klatki na Windowsie służy `Pajdflix/stremio-native/scripts/Test-PlaybackStartup.ps1`. Domyślny budżet `App` zostawia aplikacji jej progi. Parametr `-ExpectedPolicyVersion` kończy serię po wykryciu innej polityki w logu. Pole `discovery_ms` mierzy pobieranie źródeł przed automatycznym wywołaniem „Oglądaj”. Pole `click_to_first_frame_ms` wymaga właściwego tytułu, zdarzenia pierwszej klatki i zegara rozpoczętego od „Oglądaj”. Tester czeka także na potwierdzenie 30 sekund stabilnego odtwarzania i wskazuje, czy udało się je uzyskać na źródle pierwszej klatki. Przy użyciu zwykłego profilu oznacza stan cache'u jako nieustalony. Wyniki z konsoli oznaczają czas do próbek.

Macierz `Test-PlaybackStartupMatrix.ps1` używa jednego builda Windows z obsługą `-ProbeSchedule`. Opcja `-PlanOnly` zapisuje kolejność bez uruchamiania aplikacji. Właściwa seria wymaga zamkniętej bazy przygotowanej na osobnym profilu testowym z włączonymi tymi samymi dodatkami, bez historii oglądania. Dla każdej próby skrypt zakłada osobny profil i kopiuje tylko bazę. Zachowuje raport i log oraz sprząta profil testowy po udanym przebiegu skryptu.

Wariant 1+3 ma jedno główne źródło i stałe trzy sondy. Warianty 3+6, 6+9 i 9+12 określają początkową i maksymalną liczbę sond zapasowych, z możliwością rozszerzenia po 1,5 s. Każdy film dostaje wszystkie cztery warianty. Kolejność zmienia się co film i równoważy się w grupach po cztery. Porównujemy pierwszy wybrany identyfikator oraz pulę sond zapisaną w logu i sprawdzamy, czy były zgodne między wariantami. Oddzielnie raportujemy sesje, w których sieć lub dodatki zwróciły różne pule. Najpierw porównujemy odsetek poprawnych startów i odtworzeń stabilnych przez 30 sekund, potem czasy do pierwszej klatki w sparowanych sesjach. Brak obrazu i brak źródeł zachowujemy w mianowniku próby działania całej aplikacji.

Zapisujemy czas od kliknięcia „Oglądaj” do pierwszej klatki właściwego filmu lub odcinka oraz to, czy kolejne 30 sekund odtwarzania upłynęło bez zatrzymania na buforowanie i bez zmiany źródła. Zapisujemy faktyczną jakość, audio i gotowość wybranych napisów osobno. Źródło pierwsze w rankingu, źródło uruchomione jako pierwsze i źródło dające obraz identyfikujemy oddzielnie. W przypadku torrenta identyfikator obejmuje hash i indeks pliku.

Raport obejmuje każdą rozpoczętą sesję. Brak źródeł, limit czasu, błędny odcinek, `storage_full`, przerwanie przez użytkownika i brak końca logu mają osobne statusy. Wyniki zestawiamy także parami, w tym przypadki, gdy wystartowała tylko jedna wersja. Obok czasu w sesjach, które dały obraz w obu wersjach, podajemy odsetek startów wśród wszystkich rozpoczętych sesji. Szybszy start oceniamy razem z niezawodnością i zgodnością odtwarzanego tytułu.

Przed użyciem raportu zbiorczego porównujemy liczbę i identyfikatory sesji z `plan-A-B.json`, który zawiera też parametry wariantów i sumy SHA-256 testera oraz zestawu wejściowego. Limity procesu, awarie, częściowy CSV, `storage_full` i brak odpowiedzi wszystkich dodatków trafiają do `sesje-A-B.csv`. Tester zachowuje poprawnie zapisane wiersze z procesu, który się nie powiódł, i kontynuuje serię. Powtórzenia podajemy przez `--repetitions`. Zestaw sieciowy przyjmuje unikalne identyfikatory, również na poziomie odcinków. Wynik odkrywania źródeł zapisuje się osobno w `pobieranie-listy.csv`.

Do porównania rankingów na zamrożonym zestawie używamy `--suite <zestaw.json> --variant smart --variant seeders --variant smallest --repetitions 2`. Wszystkie trzy warianty sprawdzają do trzech źródeł i mają wyłączone sondy, żeby odizolować wpływ rankingu. `benchmark-first-source.py` zapisuje oddzielnie start ze źródła pierwszego w rankingu i start ze źródła wybranego jako pierwsze po sondach.

Do porównania szerokości początkowej puli sond w `benchmark-first-source.py` wybieramy `--variant adaptive-fast --variant adaptive-six --variant adaptive-wide --repetitions 6`. Testowane harmonogramy to 3 → 5 → 9, 6 → 6 → 9 oraz 9 → 9 → 9. Główna próba rusza równolegle. Każdy wariant ma to samo okno sondowania i tę samą kolejkę. Przy sześciu powtórzeniach każdy scenariusz przechodzi wszystkie kolejności wariantów. Scenariusze z końcówką `512kib` i `96kib` współdzielą odpowiedni limit transferu danych wideo na sekundę. Są to kontrolowane próby lokalne.

W porównaniu `--variant adaptive-3-to-6 --variant adaptive-6-to-9 --variant adaptive-9-to-12` zakres sond rośnie po 1,5 s. Każdy wariant dostał miejsce na główne źródło i do 12 kandydatów w zestawie testowym. Warianty mają osobne limity 6, 9 i 12 sprawdzanych zapasów. Do odtworzenia serii wczesnego startu używamy `--max-attempts 1 --repetitions 6`.

Wariant `--variant adaptive-current` uruchamia tę samą funkcję sondowania co aplikacje. Polityka 26 dopuszcza 9 sond od początku, 12 po 0,75 s i 20 po 1,5 s. Sonda ma do 4 s na metadane, oczekiwanie na miejsce i odczyt danych. Cała fala ma do 6,5 s. Jednocześnie do trzech sond może czytać dane wideo. Po uzyskaniu miejsca na odczyt sonda ma na niego do 2,5 s w ramach swojego budżetu. Scenariusze `backup-delayed-metadata`, `backup-delayed-ranges`, `backup-behind-busy-read-slots` i `twenty-first` sprawdzają opóźnione metadane, opóźniony zakres, zajęte miejsca na odczyt i dwudziesty zapas.

Polityka 27 dopuszcza potwierdzenie zapasu także przy zablokowanym zakresie potrzebnym odtwarzaczowi. Warunkiem jest brak świeżego odczytu i pusty bufor. Scenariusze `blokada-zakresu-po-pierwszych-bajtach`, `blokada-zakresu-bez-zapasu` i `blokada-zakresu-glowne-gotowe` sprawdzają przełączenie, zachowanie limitu bez zapasu i start sprawnego głównego źródła. Używają kontrolowanego progu 2 s, żeby szybko odtworzyć zablokowany odczyt.

Scenariusze `0b-szybki-kolejny`, `0b-glowne-rusza-po-16s` i `0b-zakres-rusza-po-16s` porównują pełny budżet z przejściem do kolejnego źródła po 12 s bez ani jednego bajtu. Sondy są wyłączone w obu wariantach, żeby odtworzyć brak potwierdzonego zapasu. Po skróceniu budżetu udany przypadek z dobrym kolejnym źródłem przyspieszył o około 23 s, ale oba przypadki z późnym startem utraciły odczyt. Próg 12 s pozostaje wariantem testera.

### Diagnostyka zablokowanego odczytu

Od polityki 30 tester odtwarzania Windows zapisuje liczbę bajtów przekazanych do odpowiedzi HTTP do momentu zarejestrowania pierwszej klatki MPV. Licznik jest przypisany do konkretnej próby odtworzenia torrenta i obejmuje jego żądania zakresowe, także zakończone przed klatką. `http_body_bytes_at_first_frame` pozostaje puste, gdy brakuje zweryfikowanej klatki lub pomiaru lokalnego HTTP. W takiej sesji ostatnia dostępna próbka ma osobne kolumny. Licznik obejmuje ponowione odczyty zakresu. Odtwarzacz może zużyć inną liczbę bajtów do dekodowania.

Od polityki 29 zdarzenia `playback_http_stage` rejestrują otwieranie i gotowość czytnika z identyfikatorem żądania, plikiem i zakresem. `playback_prefix_check` mierzy czas sprawdzenia początku pliku. Zdarzenie `playback_http_body` rejestruje pierwsze bajty odpowiedzi. Próbki `startup_sample` w aplikacji zawierają najdłużej oczekujący zakres, jego etap i liczbę bajtów przekazanych do odpowiedzi. Windows zestawia te dane z pobranymi bajtami pliku oraz połączonymi peerami w raporcie `Get-PlaybackStartupReport.ps1 -CsvPath`.

Zdarzenie `playback_source_probe` pokazuje, czy sonda utknęła na metadanych, oczekiwaniu na miejsce na odczyt, czy pobieraniu zakresów. Liczba znalezionych peerów nie mówi, którzy mają konkretne fragmenty. Dla tej wersji librqbit nie raportujemy dostępności żądanego fragmentu per peer.

### Plan pomiarów do optymalizacji

| Etap | Porównanie | Dane do decyzji |
| --- | --- | --- |
| Kontrola pomiaru | Lokalny zestaw z szybkim startem, zerem bajtów, późnym startem, znikającą alternatywą i odwróceniem kolejności wariantów. Losowe usterki odtwarzacza sprawdzamy osobno od deterministycznych scenariuszy. | Zgodność oczekiwanych wyników, kompletność raportu i czasy decyzji. Obie wersje muszą widzieć te same warunki scenariusza. |
| Ranking | Na 30–50 tytułach porównujemy obecny ranking z prostym rankingiem według liczby seederów i jednym wariantem zmieniającym ocenę rozmiaru lub jakości. Na osobnej próbce sprawdzamy część kandydatów z dalszych pozycji, według ustalonego losowania. | Start początkowego źródła, gotowość do 30/60/120 s oraz związek z jakością, rozmiarem pliku, formatem, deklarowanymi seederami, czasem do metadanych i dostawcą. Wyniki odcinków analizujemy również według paczek sezonów. |
| Czekanie i sondy | Przy wspólnym rankingu porównujemy obecną politykę z wcześniejszą i późniejszą reakcją na 0 B, osobnym progiem dla zastoju po pobraniu danych oraz wybranymi limitami sond, na przykład 1+1, 1+3 i stopniowym dokładaniem sond. Zestaw obserwacyjny z dłuższym limitem sprawdza, ile źródeł wystartowałoby po progach. | Czas do pierwszych bajtów i gotowości, moment ostatnich bajtów, gotowa alternatywa w chwili decyzji, liczba porzuconych prób, łączny transfer i zajętość dysku. Szansę późnego startu liczymy wśród prób nadal obserwowanych na danym progu. Próby zakończone wcześniej oznaczamy jako takie. |
| Walidacja | Bazę i najlepszy wariant porównujemy na nowych tytułach. Windows i Android osobno. Na każdej platformie wydzielamy zimny start, powrót do zapamiętanego tytułu, kolejny odcinek i przewijanie. W pilotażu uwzględniamy osobno 1080p i 4K. | Poprawny obraz do 30/60/120 s, stabilne pierwsze 30 s, błędny odcinek, jakość, audio, gotowość napisów i przełączenia po przewinięciu. Wynik wdrożeniowy opieramy najpierw na niezawodności, potem na czasie startu i kosztach sond. |

Przed zbieraniem danych zamrażamy kryterium poprawnego startu i parametry porównań. Przy ocenie pojedynczej zmiany pozostałe ustawienia są wspólne. Po pilotażu dobieramy wielkość dodatkowej próby do wykrywanej różnicy. Część tytułów rezerwujemy przed strojeniem i wykorzystujemy do końcowej oceny.

## Porównanie w aplikacji

Pierwszą serię na 30–50 tytułach na platformę wykorzystaj do pomiaru zmienności i wykrycia błędów pomiaru. Do decyzji o wdrożeniu przyjmij minimum 150 różnych tytułów na każdą ocenianą platformę. Na każdym tytule uruchom obie wersje w naprzemiennej kolejności. Uwzględnij popularne i słabo dostępne źródła. Odcinki jednego serialu mogą mieć wspólne źródła, więc przy większej liczbie takich odcinków uwzględnij zależności przy liczeniu przedziałów ufności.

Przy 0 przypadków, w których baza dała obraz, a nowa wersja go utraciła, jednostronna górna granica 95% wynosi `1 - 0.05^(1/n)`. Dla 150 niezależnych par to 1,98% wszystkich tytułów, a dla 300 par 0,99%. Raportuj osobno zyski i utraty startu. Zmierz udział wszystkich sesji z klatką do 30, 60 i 120 s oraz oszacuj zmianę czasu w sparowanych sesjach. Przy oczekiwanym zysku około 5 punktów procentowych i 10–20% par z różnym wynikiem potrzeba orientacyjnie 250–500 par na platformę do wykrycia poprawy z mocą 80% w teście jednostronnym na poziomie 5%. Wielkość serii oblicz ponownie po pilotażu.

Przed otwarciem źródła tester sprawdza rezerwę 2 GiB na woluminie swojego katalogu tymczasowego. Przy niedoborze porządkuje własny cache i mierzy miejsce ponownie. Jeśli nadal go brakuje, zapisuje `storage_full` wraz z wolnym i wymaganym miejscem w bajtach, a proces kończy się kodem błędu.

Wynik `probki_dostepne` potwierdza dostępność próbek w silniku. Pierwszą klatkę, wybór audio i napisy sprawdzamy w MPV lub Media3. Tester wykonuje odczyt w ograniczonej pamięci i trzyma niezależną kolejkę bez historii aplikacji. Połączenia testowe są wykonywane z konsolowego procesu i podlegają ustawieniom sieci systemu. Domyślne źródła testowe są podane jawnie w zestawie.

Kolumna `rzeczywisty_plik` opisuje plik odczytany z metadanych w głównej próbie. Wynik `niepotwierdzony_odcinek` oznacza, że próba została odrzucona przed odczytem próbek wideo.
