# #501 (M9d) — pomijanie kandydatów z dowiedzionym zewnętrznym rootem

## 1. Cel

Wprowadzić konserwatywną, stałokosztową optymalizację runtime, która pozwala politykom `rc` i `rc-hybrid` pominąć budowę grafu i analizę kandydata, jeżeli istnieje dowód, że kandydat posiada aktualnie zewnętrzny root spoza D, gdzie D oznacza zbiór żywych aren dynamicznych analizowanych przez kolektor.

Optymalizacja ma:

- eliminować zbędne budowanie grafów;
- ograniczać liczbę analiz;
- usuwać kwadratowe zachowanie w scenariuszach posiadających bezpośrednie zewnętrzne rooty;
- współpracować z certyfikatami M9c (#500);
- zachować dotychczasową semantykę zarządzania pamięcią;
- nie zmieniać momentu ani zbioru odzyskiwanych aren względem istniejącego algorytmu;
- nie wprowadzać nowych reverse edges;
- nie zwiększać rozmiaru `ArenaControl` ponad 64 B;
- nie wprowadzać zmian ABI ani semantyki języka.

M9d jest optymalizacją konserwatywną. Brak dowodu zewnętrznego roota oznacza powrót do istniejącego algorytmu, nie zmianę decyzji o żywotności.

## 2. Baza i organizacja pracy

Planowana baza:

    origin/main = db89c2b

Przed rozpoczęciem implementacji:

1. Wykonać fetch i zweryfikować aktualny stan origin/main.
2. Jeżeli baza się zmieniła, sprawdzić wpływ nowych zmian na plan.
3. Utworzyć osobny worktree `.worktrees/501-m9d`.
4. Nie modyfikować brudnego drzewa `feat/418-p3-followup`.
5. Nie wykonywać niezwiązanych refaktoryzacji.

Kolejność zadań:

- preferowane wykonanie #501 przed #507;
- wcześniej zweryfikować, czy #507 nie dostarcza niezmienników wymaganych przez #501;
- po implementacji #501 ponownie ocenić zasadność i zakres #507.

## 3. Diagnoza problemu

Dane M9c wskazują, że certyfikat #500 nie eliminuje samego kosztu budowania grafu.

Dla `phased`, N=3000, polityka `rc`:

- 6001 analiz;
- około 27 mln odwiedzin members i edges.

Według dotychczasowej analizy MIR bufor Vec występujący w benchmarku znajduje się w arenie leksykalnej, przez co poszczególne węzły posiadają rzeczywiste zewnętrzne rooty.

Należy zweryfikować tę obserwację pomiarem runtime.

Hipoteza M9d:

Bezpośredni świadek zewnętrznego roota pozwoli uniknąć kwadratowego kosztu budowy grafu w scenariuszach:

- phased;
- repeat_decrement;
- repeat_decrement_big_live_graph;
- small_dead_cycle;
- scc;
- chain;
- mixed_100.

Potencjalnie optymalizacja może usunąć do 20 z 44 timeoutów zaobserwowanych podczas wcześniejszego smoke.

Jest to hipoteza do zweryfikowania, nie kryterium gwarantowanego wyniku.

Scenariusz fanout może nie uzyskać istotnego przyspieszenia, ponieważ wymaga dowodzenia pośredniej ścieżki do roota.

Świadkowie pośredni nie należą do zakresu M9d.

## 4. Model formalny

### 4.1. Definicje

D — zbiór aren należących do domeny dynamicznej kolektora w stabilnym punkcie obserwacji.

S(v) — strong_count areny v.

I(v) — rzeczywisty wkład wszystkich wewnętrznych lease'ów pochodzących z D do strong_count areny v.

E(v) — wkład zewnętrznych lease'ów do strong_count areny v.

U(v) — konserwatywne górne ograniczenie wewnętrznego wkładu I(v), przechowywane jako internal_max.

Przed implementacją należy zweryfikować i udokumentować zgodność następującego modelu z istniejącym runtime:

    S(v) = I(v) + E(v)

Jeżeli istnieją dodatkowe składniki strong_count, należy:

- jawnie je sklasyfikować;
- uwzględnić wszystkie składniki, które nie stanowią dowodu zewnętrznego roota;
- odpowiednio rozszerzyć definicję I(v).

Niedopuszczalne jest utożsamianie liczby krawędzi grafu z liczbą lease'ów bez wcześniejszego udowodnienia ich relacji.

W szczególności należy rozróżnić:

- slot;
- referencję;
- lease;
- strong root;
- hidden root;
- krawędź ledgera;
- krawędź grafu kolektora;
- zdarzenie E2 bez zmiany RC.

### 4.2. Główny niezmiennik

Dla każdej areny v, której licznik posiada znaną wartość:

    U(v) >= I(v)

Zawyżanie U(v) jest dozwolone.

Zaniżanie U(v) jest niedopuszczalne.

Zawyżenie powoduje wyłącznie false negative optymalizacji, czyli wykonanie analizy, której potencjalnie można było uniknąć.

Zaniżenie może powodować błędne pominięcie kandydata oraz zatrzymanie martwych aren.

### 4.3. Lemat bezpośredniego zewnętrznego roota

Jeżeli:

    S(v) > U(v)

oraz:

    U(v) >= I(v)

to:

    S(v) > I(v)

a więc:

    E(v) > 0

Pod warunkiem zgodności modelu z semantyką istniejącego kolektora oznacza to, że arena v posiada przynajmniej jeden zewnętrzny root.

Taka arena nie może należeć do zbioru aren odzyskiwanych w tej kolekcji.

Jeżeli:

    S(v) <= U(v)

nie wyciągamy żadnego wniosku dotyczącego żywotności areny.

### 4.4. Lemat usuwania seeda

Należy osobno udowodnić, że usunięcie dowiedzionego żywego kandydata z listy seeds nie zmienia końcowego zbioru odzyskiwanych aren.

Dowód musi uwzględnić:

- kierunek traversalu grafu;
- propagację żywotności;
- sposób budowania domknięcia kandydatów;
- równoległe seeds;
- współdzielone SCC;
- istniejące zasady kwalifikowania obszaru analizy.

Nie wystarczy udowodnić, że sam seed jest żywy.

Należy wykazać, że jego usunięcie nie eliminuje żadnej martwej areny, którą dotychczasowy algorytm powinien odzyskać w tej kolekcji.

Jeżeli aktualny model grafu nie pozwala udowodnić tego lematu, należy zatrzymać implementację i zgłosić REWORK.

## 5. Reprezentacja licznika

Dodać do ArenaControl pole:

    internal_max: u32

Wykorzystać istniejący padding, bez zwiększania rozmiaru struktury.

Wymagania:

- ArenaControl nadal ma 64 B;
- brak dodatkowych alokacji;
- brak dodatkowych struktur per arena;
- brak reverse edges;
- brak nowych lookupów na gorącej ścieżce store;
- brak zmian ABI.

Dodać asercje rozmiaru oraz wymagane testy layoutu na wspieranych platformach.

Sprawdzić również inicjalizację, recykling i zgodność istniejących założeń dotyczących alignmentu.

### 5.1. Stan UNKNOWN

Zarezerwować:

    u32::MAX = UNKNOWN

UNKNOWN oznacza brak wystarczającej wiedzy do zastosowania pruningu.

W tym stanie:

- pruning jest niedozwolony;
- inkrementacja zachowuje UNKNOWN;
- dekrementacja zachowuje UNKNOWN.

Nasycenie jest sticky.

Nie wolno wykonywać zwykłego saturating_sub na UNKNOWN ani przywracać normalnej wartości licznika przez usuwanie referencji.

Wyjście z UNKNOWN wymagałoby pełnej, poprawnej rekonstrukcji licznika.

Rekonstrukcja nie należy do zakresu M9d.

## 6. Aktualizacja licznika

### 6.1. Zasada inkrementacji

Każde zdarzenie zwiększające rzeczywisty wewnętrzny wkład do RC musi:

- odpowiednio zwiększyć internal_max; albo
- posiadać dowód, że ten wkład został już uwzględniony; albo
- ustawić internal_max na UNKNOWN.

Inkrementacja musi być widoczna najpóźniej w momencie, w którym nowy wkład wewnętrzny staje się widoczny dla kolektora.

Audyt obejmuje co najmniej:

- store do slotu ownera z D;
- strong i hidden roots;
- register_glue;
- E2 bez zmiany RC;
- tworzenie i kopiowanie referencji;
- przenoszenie referencji;
- zmianę właściciela;
- referencje w kontenerach;
- glue struktur i enumów;
- inicjalizację i niszczenie aren.

Lista zdarzeń musi zostać zweryfikowana względem rzeczywistego kodu runtime.

Nie należy zakładać, że lista zawarta w planie jest kompletna.

### 6.2. Deduplikacja store i register_glue

Preferowany model:

    (owner, slot, target)

reprezentuje ten sam logiczny wkład, o ile istniejący runtime pozwala jednoznacznie ustalić jego tożsamość.

Para store -> register_glue tego samego wkładu powinna być uwzględniana jeden raz, jeżeli istnieje tani i udowodniony mechanizm deduplikacji.

Nie wprowadzać:

- dodatkowego HashMap;
- nowego ledgera;
- reverse edges;
- nowych lookupów w store;
- dodatkowej per-slot bookkeeping wyłącznie dla M9d.

Jeżeli dokładna deduplikacja wymagałaby naruszenia powyższych ograniczeń, preferować konserwatywne nadliczenie.

Nadliczenie jest poprawne tylko pod warunkiem zachowania niezmiennika podczas późniejszych dekrementacji.

### 6.3. Zasada dekrementacji

Dekrementacja jest dopuszczalna wyłącznie wtedy, gdy istnieje dowód, że:

1. usuwany wkład był wcześniej uwzględniony w internal_max;
2. jego usunięcie jest rzeczywiste;
3. ten sam wkład nie został już odjęty;
4. dekrementacja nie naruszy niezmiennika U(v) >= I(v).

Sama znajomość ownera należącego do D nie jest wystarczającym dowodem.

Preferowane miejsca dekrementacji:

- nadpisanie slotu w store;
- run_drops dla jednoznacznie zidentyfikowanych wkładów.

Domyślnie nie odejmować w:

- move_ref;
- bork_ref_drop;
- glue enumów;
- ścieżkach o niejednoznacznym ownerze.

Jeżeli audyt wykaże, że któraś z tych operacji może zwiększać I(v), należy wykonać odpowiednią inkrementację albo przejście do UNKNOWN.

Nie wolno dopuścić do cichego underflow.

Nieudowodniona dekrementacja oznacza pozostawienie zawyżonego licznika, nie próbę zgadywania.

## 7. Dynamiczna przynależność do D

Należy udowodnić, że żadna operacja nie zwiększa I(v) wyłącznie przez zmianę przynależności ownera do D bez równoczesnej aktualizacji U(v).

Audyt obejmuje:

- tworzenie aren;
- rejestrację w D;
- promocję i zmianę klasyfikacji;
- przeniesienie własności;
- wygaszanie aren;
- opuszczanie D;
- recykling ArenaControl;
- istniejące referencje podczas zmiany stanu ownera.

Jeżeli wejście istniejącego ownera do D z aktywnymi referencjami jest niemożliwe, udokumentować odpowiedni niezmiennik.

Jeżeli jest możliwe, należy:

- uwzględnić wszystkie nowo wewnętrzne wkłady; albo
- ustawić liczniki dotkniętych celów na UNKNOWN.

Nie wprowadzać kosztownego traversalu wyłącznie w celu zachowania skuteczności pruningu.

Jeżeli poprawność wymaga nowej architektury śledzenia ownerów, zatrzymać implementację i zgłosić REWORK.

## 8. Synchronizacja i spójność obserwacji

Odczyty strong_count i internal_max muszą reprezentować spójny stan runtime.

W szczególności niedopuszczalne jest:

- odczytanie nowego strong_count ze starym internal_max;
- odczytanie internal_max po dekrementacji przed usunięciem odpowiadającego mu wkładu;
- wykorzystanie dowodu po utracie jego ważności.

Preferować istniejące:

- safepointy;
- blokady;
- gwarancje izolacji;
- snapshoty kolektora.

Nie wprowadzać nowych blokad globalnych ani nowych operacji atomowych bez uzasadnienia ich konieczności.

Należy udokumentować, dlaczego w momencie zastosowania pruningu porównanie S(v) > U(v) jest poprawne również w modelu wielowątkowym Borka.

Jeżeli nie istnieje gwarancja stabilnej obserwacji, w tym miejscu pruning musi być wyłączony.

## 9. Integracja z policy i collector

### 9.1. Zakres

Pruning stosować dla zwykłej ścieżki kandydatów w:

- rc;
- rc-hybrid.

Bez zmian pozostawić:

- tracing;
- Forced Collection;
- EAGER;
- zwykłą nieobjętą optymalizacją ścieżkę bork_gc_poll.

Należy rozdzielić konkretne tryby i entrypointy zgodnie z rzeczywistym call graphem.

Sam fakt wywołania funkcji bork_gc_poll nie może prowadzić do przypadkowego włączenia lub wyłączenia pruningu w niewłaściwej polityce.

### 9.2. Kolejność

1. Obsłużyć istniejącą logikę polityki i obowiązkowych Full Collections.
2. Sprawdzić istniejący certyfikat M9c.
3. Dla nierozstrzygniętych seeds zastosować external-root pruning.
4. Przekazać pozostałe seeds do dotychczasowego kolektora.
5. Rozstrzygnąć generację zgodnie z istniejącym kontraktem.
6. Zaktualizować telemetrię.

Pseudokod koncepcyjny:

    process_candidates(batch):
        preserve_required_collection_policy(batch)

        if valid_existing_certificate(batch):
            return existing_certificate_path(batch)

        remaining = []

        for candidate in batch:
            if proven_external_root(candidate):
                record_pruned(candidate)
            else:
                remaining.push(candidate)

        if remaining.is_empty():
            resolve_pruned_generation()
            preserve_pending_full_requests()
            return

        run_existing_collector(remaining)

Pseudokod nie narzuca nowej alokacji ani ponownego kopiowania listy.

Preferować filtrowanie in-place lub istniejące bufory runtime.

Koszt sprawdzenia pojedynczego kandydata:

    O(1)

Koszt pruningu batcha K kandydatów:

    O(K)

Dodatkowa pamięć per arena:

    4 B logicznie,
    0 B fizycznego wzrostu ArenaControl.

### 9.3. Limit 1024 kandydatów i Full Collection

Rozróżnić:

- Full wymagane przez istniejącą politykę;
- Full wymuszane przez rozmiar lokalnej analizy;
- Forced Full;
- Full wynikające z budżetu hybrid.

Nie wolno skasować obowiązkowego Full tylko dlatego, że pruning usunął część lub wszystkich kandydatów.

Full może odzyskać również martwe areny niezwiązane z przyciętymi seeds.

Przeliczenie progu 1024 po pruningu jest dozwolone wyłącznie po udowodnieniu, że:

- próg dotyczy jedynie kosztu lokalnej analizy;
- nie utracimy odzyskania innych aren;
- nie zmieniamy momentu odzyskania;
- nie naruszamy kontraktu polityki.

Jeżeli dowodu nie da się przeprowadzić, zachować pierwotną decyzję o Full.

Dodać test z martwym, rozłącznym cyklem, który może zostać odzyskany wyłącznie przez istniejące Full.

### 9.4. Budżet rc-hybrid

Rozdzielić:

- faktycznie wykonaną pracę;
- telemetrię kosztu;
- semantyczne liczniki i stan polityki decydujące o przyszłym Full.

Przycięci kandydaci nie generują kosztu niewykonanej analizy.

Nie oznacza to automatycznie, że można zmienić semantyczny stan planowania przyszłych kolekcji.

Zachować istniejący moment obowiązkowych Full, chyba że udowodniono równoważność nowego rozliczenia.

Dodać testy sekwencji wielu poll, mieszanych batchy oraz przekraczania budżetu.

Zmiana semantyki polityki hybrid nie należy do zakresu #501.

## 10. Utrata ostatniego zewnętrznego roota

Pruning jest dowodem dotyczącym aktualnego, stabilnego stanu.

Nie oznacza trwałego zakwalifikowania areny jako żywej.

Należy udowodnić następujący kontrakt:

- T0: arena posiada zewnętrzny root;
- T1: kandydat zostaje przycięty;
- T2: ostatni zewnętrzny root znika;
- T3: istniejący mechanizm runtime ponownie kwalifikuje arenę do analizy;
- T4: martwy cykl zostaje odzyskany w tym samym momencie, w którym odzyskałby go dotychczasowy algorytm.

Audyt musi uwzględnić:

- zwykły ref_drop;
- nadpisanie roota;
- niszczenie ownera;
- hidden roots;
- przeniesienie własności;
- zmiany bez modyfikacji RC;
- invalidację certyfikatu;
- skonsumowanie generacji.

Nie wolno utracić zdarzenia kwalifikującego arenę do kolejnej analizy przez wcześniejsze rozstrzygnięcie generacji.

## 11. Integracja z certyfikatami M9c

Certyfikaty #500 zachowują własne znaczenie.

Świadek external-root:

- jest lokalnym dowodem żywotności;
- nie stanowi automatycznie certyfikatu całego grafu;
- nie dowodzi niezmienności grafu;
- nie może być bezwarunkowo przenoszony pomiędzy generacjami.

Batch składający się wyłącznie z przyciętych seeds może zostać rozstrzygnięty bez analizy.

Wydanie standardowego certyfikatu M9c jest dopuszczalne wyłącznie wtedy, gdy spełniony jest jego istniejący kontrakt.

Nie wolno:

- tworzyć certyfikatu obejmującego nieodwiedzone fragmenty grafu bez dowodu;
- podszywać świadków żywotności pod certyfikat SCC;
- rozszerzać ważności certyfikatu bez odpowiedniej invalidacji.

Jeżeli bezpieczne wydanie certyfikatu dla przyciętego batcha nie jest możliwe, rozstrzygnąć generację bez wydawania takiego certyfikatu.

Nowy format certyfikatu wymagałby osobnej decyzji architektonicznej i nie jest obowiązkową częścią M9d.

## 12. Opcjonalne ucinanie domknięcia

Rozróżnić dwie niezależne optymalizacje:

A. Seed pruning — usuwanie żywych kandydatów przed budową grafu.

B. Closure pruning — zatrzymywanie traversalu przy napotkaniu dowiedzionego żywego węzła.

Obowiązkowym zakresem #501 jest wyłącznie A.

B może potencjalnie pomóc w scenariuszu, w którym mały martwy cykl wskazuje na bardzo duży żywy SCC.

Wstępny pomiar powinien oszacować potencjał B, ale nie oznacza on jeszcze zgody na implementację.

Closure pruning wymaga osobnego lematu obejmującego:

- kierunek krawędzi;
- propagację żywotności;
- incoming i outgoing edges;
- współdzielone części domknięcia;
- kompletność zbioru odzyskiwanych aren.

Jeżeli B daje istotny dodatkowy zysk, przedstawić:

- pomiar;
- dowód;
- przewidywany zakres zmian;
- rekomendację osobnego issue albo rozszerzenia #501.

Nie implementować B bez decyzji właściciela projektu.

## 13. Etap M0 — pomiar przed implementacją

Przed zmianami produkcyjnymi przygotować jednorazową diagnostykę poza właściwym PR.

Diagnostyka może wykorzystywać kosztowne dokładne obliczenia, lecz nie może trafić na produkcyjną ścieżkę runtime.

Zmierz:

1. Rzeczywiste I(v) każdego kandydata.
2. Rzeczywiste E(v).
3. Odsetek kandydatów posiadających bezpośredni zewnętrzny root.
4. Odsetek batchy możliwych do całkowitego przycięcia.
5. Przewidywane members i edges po seed pruning.
6. Przewidywany koszt po opcjonalnym closure pruning.
7. Liczbę kandydatów oddalonych o jedną krawędź od roota.
8. Wpływ istniejącego certyfikatu M9c.
9. Różnicę pomiędzy leksykalnym i dynamicznym holderem Vec.

Scenariusze pomiarowe:

- phased;
- scc;
- chain;
- repeat_decrement;
- small_dead_cycle;
- mixed_100;
- fanout.

Wyniki należy raportować z jednoznaczną konfiguracją K/WORK/N, polityką oraz SHA.

Przedstawić również szacunek redukcji pracy, a nie tylko liczbę kandydatów posiadających root.

### 13.1. Bramka decyzyjna M0

Preferowany wynik:

- co najmniej 10x mniej pracy związanej z budową grafu w phased;
- co najmniej 10x mniej pracy w scc lub chain.

Jeżeli oba warunki są spełnione, rekomendacja CONTINUE.

Jeżeli nie są spełnione, ale pomiary wskazują na znaczący zysk w innych reprezentatywnych scenariuszach, przedstawić uzasadnienie REWORK/CONTINUE.

Jeżeli potencjał jest marginalny albo koszt nie daje uzasadnienia, rekomendacja REJECT.

Nie odrzucać automatycznie optymalizacji wyłącznie na podstawie pojedynczego syntetycznego benchmarku.

### 13.2. STOP

Po M0 przedstawić właścicielowi projektu:

- wyniki pomiarów;
- lemat bezpośredniego roota;
- lemat seed pruning;
- analizę jednostki zliczania;
- rekomendację CONTINUE, REWORK albo REJECT.

Nie rozpoczynać implementacji produkcyjnej przed uzyskaniem decyzji.

## 14. Etap M1 — RFC 0008

Zaktualizować RFC 0008 przed wdrożeniem produkcyjnym.

Uzupełnić odpowiednie sekcje §9.2, §9.4 i §9.6, po sprawdzeniu aktualnej numeracji.

RFC musi zawierać:

- formalną definicję D;
- jednostkę licznika;
- model strong_count;
- główny niezmiennik;
- lemat zewnętrznego roota;
- lemat seed pruning;
- zasady inkrementacji i dekrementacji;
- UNKNOWN;
- zmiany członkostwa w D;
- spójność obserwacji;
- utratę ostatniego roota;
- współpracę z M9c;
- wpływ na threshold 1024;
- zasady rc-hybrid;
- ograniczenia i fallback.

Udokumentować, że internal_max jest abstrakcją konserwatywną, a nie drugim dokładnym reference counterem.

## 15. Etap M2 — implementacja i audyt licznika

Prawdopodobne pliki:

- arena.rs;
- refs.rs;
- istniejące ścieżki glue i ledger.

Dokładny zakres ustalić po audycie.

Wymagania:

- najpierw testy;
- następnie infrastruktura licznika;
- następnie aktualizacje w istniejących ścieżkach;
- bez aktywowania pruningu do czasu przejścia testów niezmiennika.

Przygotować tabelę audytową każdej istotnej operacji:

    Operacja
    Zmiana rzeczywistego wkładu I
    Zmiana internal_max
    Dowód bezpieczeństwa
    Test pokrywający operację

W debug-runtime porównywać internal_max z niezależnym stanem referencyjnym przed każdą kolekcją.

Oracle nie może wyliczać oczekiwanego I(v) przy użyciu tego samego mechanizmu, który aktualizuje internal_max.

Jeżeli ledger nie pozwala niezależnie odtworzyć rzeczywistego wkładu do RC, rozszerzyć diagnostykę testową poza produkcyjną ścieżką.

## 16. Etap M3 — aktywacja pruningu

Prawdopodobne pliki:

- policy.rs;
- collector.rs.

Kolejność:

1. Wdrożyć predykat proven_external_root.
2. Dodać obsługę UNKNOWN.
3. Zintegrować pruning z istniejącą ścieżką rc.
4. Zweryfikować rc-hybrid.
5. Obsłużyć pusty batch.
6. Zachować obowiązkowe Full.
7. Zweryfikować generacje i certyfikaty.
8. Uruchomić oracle Full.

Nie zmieniać jednocześnie algorytmu SCC, propagacji żywotności ani budowy grafu pozostałych kandydatów.

## 17. Testy poprawności

### 17.1. Testy licznika

- pojedyncza wewnętrzna referencja;
- pojedynczy zewnętrzny root;
- wiele równoległych wkładów;
- store i register tego samego slotu;
- ponowna rejestracja;
- nadpisanie slotu;
- usunięcie referencji;
- move_ref;
- E2 bez zmiany RC;
- strong i hidden roots;
- glue struktur i enumów;
- brak nieudowodnionych dekrementacji;
- nasycenie UNKNOWN;
- sticky UNKNOWN po usunięciu referencji;
- brak underflow;
- inicjalizacja i recykling ArenaControl;
- zmiana członkostwa ownera w D, jeżeli jest możliwa.

### 17.2. Testy semantyczne

- martwy cykl z RC > 0;
- żywy cykl z zewnętrznym rootem;
- utrata ostatniego zewnętrznego roota;
- podmiana roota;
- ponowne zakwalifikowanie przyciętej areny;
- żywy dynamiczny holder Vec;
- martwy dynamiczny holder Vec;
- leksykalny holder Vec;
- hidden backward;
- mieszany batch żywych i martwych seeds;
- całkowicie przycięty batch;
- współdzielone SCC;
- wiele seeds w tym samym grafie;
- mały martwy cykl wskazujący na duży żywy SCC.

### 17.3. Testy polityk

- rc;
- rc-hybrid;
- tracing bez zmian;
- Forced bez zmian;
- EAGER bez zmian;
- próg dokładnie poniżej 1024;
- próg dokładnie 1024;
- próg powyżej 1024;
- próg po usunięciu części seeds;
- obowiązkowe Full przy całkowicie przyciętym batchu;
- rozłączny martwy cykl wymagający Full;
- przekroczenie budżetu hybrid w kolejnych poll;
- invalidacja certyfikatu M9c;
- konsumpcja generacji;
- utrata roota po wydaniu wcześniejszego certyfikatu.

### 17.4. Oracle i porównanie semantyczne

Istniejący oracle Full powinien weryfikować zbiór odzyskiwanych aren każdej kolekcji R.

Rozszerzyć trace_of o wariant z pruningiem.

Porównać przebieg:

    baseline bez M9d
    runtime z M9d

Sprawdzić:

- identyczność zbioru odzyskiwanych aren;
- zgodność momentu odzyskania;
- brak utraconych kandydatów;
- brak dodatkowej retencji wynikającej z błędnego pruningu;
- zgodność obowiązkowych Full;
- prawidłowe rozstrzygnięcie generacji.

Jeżeli istniejący oracle porównuje jedynie końcowy zbiór aren, rozszerzyć testy o chronologię kolekcji.

### 17.5. Mutation testing

W niezależnym debug/test oracle sprawdzić, że testy wykrywają co najmniej:

- celowe pominięcie wymaganej inkrementacji;
- nadmiarową dekrementację;
- dwukrotną dekrementację tego samego wkładu;
- utratę sticky UNKNOWN;
- utratę ponownej kwalifikacji po zniknięciu roota;
- błędne pominięcie obowiązkowego Full.

Mutacje nie mogą pozostawać w kodzie produkcyjnym.

### 17.6. Test długowiecznej areny

Dodać test churnu referencji przy długotrwałym ownerze.

Przykładowe punkty pomiarowe:

- 1000 operacji;
- 10 000 operacji;
- 100 000 operacji;
- opcjonalnie 1 000 000 operacji poza domyślną szybką suitą.

Mierzyć:

- internal_max;
- rzeczywisty wewnętrzny wkład;
- rozbieżność pomiędzy nimi;
- liczbę UNKNOWN;
- skuteczność pruningu;
- odzyskiwanie martwych aren.

Celem jest wykrycie degradacji skuteczności optymalizacji podczas długotrwałego działania procesu.

Nie implementować mechanizmu rekonstrukcji licznika w ramach #501.

## 18. Telemetria

Dodać linię:

    bork gc prune:

Minimalny zakres:

- original_seeds;
- checked_seeds;
- pruned_seeds;
- remaining_seeds;
- hits;
- misses;
- unknown;
- fully_pruned_batches;
- resolved_generations;
- executed_analyses.

Zachować dotychczasowe znaczenie istniejących liczników.

Przykładowe równania:

    checked_seeds = hits + misses

    pruned_seeds = hits

    remaining_seeds =
        original_seeds - pruned_seeds

    unknown <= misses

Równania dostosować do rzeczywistego zakresu telemetrii, szczególnie gdy certyfikat, Full albo inna ścieżka rozstrzygają batch przed pruningiem.

Jawnie zdefiniować populację każdego licznika, aby nie porównywać seeds z różnych etapów pipeline.

Nie raportować unikniętych members i edges jako dokładnej produkcyjnej metryki, ponieważ pominięty graf nie został zbudowany.

Unikniętą pracę szacować przez porównanie A/B przy identycznym workloadzie.

Zaktualizować:

- schema do wersji 6, jeżeli nadal jest aktualną następną wersją;
- validate_memo;
- check_stable;
- parser telemetrii;
- testy kompatybilności raportów.

Telemetria nie może wprowadzać dodatkowego kosztu na gorącej ścieżce przy domyślnej wyłączonej diagnostyce.

## 19. Koszt runtime i strategia benchmarkowa

### 19.1. Benchmark bazowy

Porównanie A/B względem:

- db89c2b lub zweryfikowanej aktualnej bazy;
- M8 dla odpowiednich istniejących bramek regresji.

Konfiguracje, build flags, workload i host muszą być porównywalne.

### 19.2. Obowiązkowe scenariusze celowane

Scenariusze z oczekiwanym zyskiem:

- phased;
- scc;
- chain;
- repeat_decrement;
- repeat_decrement_big_live_graph;
- small_dead_cycle.

Scenariusze kontrolne:

- fanout;
- mixed_100;
- op_ref_update;
- Off;
- pre-gate;
- churn długowiecznego ownera.

Wykonać pomiary w odpowiednich konfiguracjach rc i rc-hybrid.

Przynajmniej dla głównych scenariuszy sprawdzić kilka rosnących wartości N, aby odróżnić faktyczną poprawę złożoności od stałego przyspieszenia.

### 19.3. Metryki

Raportować:

- liczbę analiz;
- members visited;
- edges visited;
- czas budowy grafu, jeżeli dostępny;
- throughput;
- czas pojedynczych operacji;
- skuteczność pruningu;
- UNKNOWN;
- wpływ na certyfikaty M9c;
- koszt aktualizacji licznika;
- zachowanie długotrwałego churnu.

Licznik wykonanych analiz nie może być jedyną metryką sukcesu.

### 19.4. Konfiguracje K/WORK

Wykorzystać istniejące konfiguracje:

- 1/0;
- 256/64;
- 4096/16384.

Nie wykonywać pełnego iloczynu wszystkich scenariuszy i konfiguracji, jeśli nie jest to konieczne do oceny M9d.

Dobrać celowane konfiguracje do wcześniejszych problematycznych scenariuszy.

Nie zmieniać domyślnych K/WORK.

### 19.5. Bramki regresji

Zachować istniejący próg 3% dla Off i pre-gate.

Szczególnie obserwować:

    op_ref_update / rc

Jeżeli pomiar jest zbyt zaszumiony, nie oznaczać wyniku jako PASS.

Raportować UNRESOLVED wraz z wynikami i warunkami pomiaru.

Jeżeli koszt aktualizacji internal_max przekracza dopuszczalny próg, rozważyć tani fallback dla aren sprzed bramki wyłącznie pod warunkiem zachowania poprawności i sticky UNKNOWN.

Jeżeli fallback nie eliminuje regresji, rekomendacja REWORK.

### 19.6. Izolacja zysku M9d od M9c

Wykonać celowane porównanie:

- istniejąca baza M9c;
- M9c + M9d;
- wariant eksperymentalny z wyłączonym M9c, jeżeli potrzebny do identyfikacji niezależnego zysku M9d.

Nie wprowadzać nowej produkcyjnej zmiennej środowiskowej.

Preferować osobne archiwum eksperymentalne albo istniejący mechanizm diagnostyczny.

### 19.7. Zakaz pełnej kampanii lokalnej

Nie uruchamiać lokalnie:

- pełnego smoke obejmującego 256 komórek;
- pełnej kampanii accept --runs 5;
- pełnej kombinatorycznej macierzy benchmarków M8/M9;
- długich benchmarków niezwiązanych bezpośrednio z #501.

Nie powtarzać całej kampanii po każdym fixie.

Pełne benchmarki zostają przeniesione do zbiorczej kampanii #503.

W #501 wymagane są jedynie celowane pomiary pozwalające ocenić poprawność, potencjał i regresje tej konkretnej optymalizacji.

Timeouty, niewykonane testy i brak izolowanego hosta raportować odpowiednio jako:

- BLOCKED;
- NOT_RUN;
- UNRESOLVED.

Nie przedstawiać braku pomiarów jako potwierdzonego sukcesu.

## 20. Organizacja testów lokalnych

Lokalnie wykonywać tylko testy celowane, z ograniczeniem równoległości -j1.

Zakres:

- runtime release;
- runtime debug;
- invariant oracle;
- lease oracle/audit;
- safepointy;
- placement;
- testy polityki;
- testy telemetrii;
- celowane regresje #501.

Szerszą suitę regresji pozostawić CI.

Jeżeli pojawi się błąd w istniejącym teście, najpierw ustalić, czy jest związany z #501.

Nie naprawiać niezwiązanych problemów w tym samym PR.

## 21. Raport końcowy

Zaktualizować:

    docs/mir/adaptive-benchmark.md

Zapisać dane w:

    docs/mir/data/501-m9d/

Raport powinien zawierać:

1. SHA bazy i implementacji.
2. Konfigurację maszyny.
3. Wyniki M0.
4. Wyniki audytu licznika.
5. Dowody poprawności.
6. Zakres wykonanych testów.
7. Wyniki A/B.
8. Skalowanie wraz ze wzrostem N.
9. Wpływ na Off i pre-gate.
10. Wyniki op_ref_update.
11. Skuteczność po długotrwałym churnie.
12. Wpływ na M9c.
13. Ograniczenia UNKNOWN.
14. Wyniki BLOCKED/NOT_RUN/UNRESOLVED.
15. Kryteria pozostające do weryfikacji w #503.
16. Rekomendację KEEP/REWORK/REJECT.

Nie sugerować, że hipotetyczne przyspieszenie zostało osiągnięte, jeżeli pomiar nie został wykonany.

## 22. Kryteria akceptacji

### Poprawność — obowiązkowe

- Zachowany niezmiennik internal_max >= internal_D.
- Poprawnie zdefiniowana jednostka zliczania.
- Brak fałszywych świadków zewnętrznego roota.
- Brak dodatkowej retencji.
- Identyczny zbiór i moment odzyskiwania aren.
- Zachowane obowiązkowe Full.
- Poprawna obsługa utraty ostatniego roota.
- Poprawne generacje i certyfikaty.
- Przechodzące oracle i testy mutacyjne.
- Spójna obserwacja licznika i RC.

### Architektura — obowiązkowe

- ArenaControl nadal 64 B.
- Brak zmian ABI.
- Brak reverse edges.
- Brak nowych produkcyjnych lookupów w store.
- Brak nowych alokacji per arena.
- Brak dodatkowych globalnych blokad.
- Brak zmian języka i kompilatora poza ewentualnymi testami.
- Brak niezwiązanych refaktoryzacji.

### Wydajność

- Udowodniona redukcja pracy w scenariuszach posiadających bezpośrednie zewnętrzne rooty.
- Potwierdzone skalowanie głównych scenariuszy.
- Brak potwierdzonej regresji przekraczającej istniejące bramki.
- Jawnie udokumentowany koszt pruningu i aktualizacji licznika.
- Jawnie udokumentowana degradacja skuteczności, jeżeli występuje.

Pełna kampania accept nie stanowi lokalnego warunku merge dla #501.

Pozostaje jednak obowiązkową zbiorczą bramką M9 w #503.

## 23. Decyzja KEEP / REWORK / REJECT

KEEP:

- wszystkie niezmienniki są udowodnione;
- testy poprawności przechodzą;
- celowane A/B wykazuje istotny zysk;
- nie ma potwierdzonej niedopuszczalnej regresji.

REWORK:

- koncepcja daje obiecujący zysk, ale wymaga dopracowania licznika;
- występuje istotna regresja gorącej ścieżki;
- nie można jeszcze udowodnić interakcji z polityką;
- skuteczność ulega istotnej degradacji;
- dowody lub testy są niekompletne.

REJECT:

- nie można zachować głównego niezmiennika w aktualnej architekturze;
- wymagane byłyby nowe kosztowne struktury;
- potencjał zysku nie uzasadnia kosztu;
- optymalizacja narusza semantykę kolektora.

REJECT dotyczy tej implementacji lub tego podejścia, nie całej koncepcji dowodzenia zewnętrznych rootów.

## 24. Poza zakresem

- Pośrednie ścieżki prowadzące do zewnętrznego roota.
- Optymalizacja fanout przez propagację świadków.
- Closure pruning bez osobnej decyzji.
- Certyfikaty lokalne #502.
- Zmiana domyślnych K/WORK #503.
- Pełna kampania benchmarkowa #503.
- Dynamiczna rekonstrukcja internal_max.
- Reverse edges.
- Automatyczna klasyfikacja Ref jako WeakRef.
- Zmiany algorytmu SCC.
- Scalanie i dzielenie aren.
- Zmiana semantyki polityk kolektora.

## 25. Oczekiwany rezultat architektoniczny

Po poprawnej implementacji M9d pipeline runtime powinien umożliwiać:

1. Rozstrzygnięcie przypadku przez istniejący reference counting.
2. Wykorzystanie ważnego certyfikatu M9c.
3. Udowodnienie bezpośredniego zewnętrznego roota bez budowania grafu.
4. Zbudowanie grafu tylko dla nierozstrzygniętych kandydatów.
5. Wykonanie standardowej analizy dla pozostałych przypadków.
6. Wykonanie Full zgodnie z istniejącą polityką.

M9d nie zastępuje kolektora.

M9d zmniejsza liczbę sytuacji, w których kolektor musi wykonać kosztowną pracę.
