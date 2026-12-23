# #511 — Batch Root Propagation
## Kompletny plan implementacyjny, rewizja 2

## 1. Cel

Rozszerzyć mechanizm external-root pruning z #501/M9d o ograniczone dowodzenie żywotności kandydatów poprzez propagację osiągalności od kandydatów posiadających bezpośredni, dowiedziony zewnętrzny root.

Główny oczekiwany rezultat:

- adaptive_fanout N=100 000 przestaje osiągać TIMEOUT;
- budowa grafu skaluje się liniowo w badanych konfiguracjach;
- polityki rc i rc-hybrid korzystają z optymalizacji;
- nie powstaje dodatkowy koszt w store, retain i release;
- nie zwiększa się rozmiar ArenaControl;
- nie zmienia się semantyka odzyskiwania pamięci.

Optymalizacja ma pozostać lokalna, ograniczona budżetem i konserwatywna.

Brak możliwości udowodnienia żywotności kandydata oznacza fallback do istniejącego algorytmu, a nie zmianę decyzji o jego żywotności.

## 2. Baza i organizacja pracy

Planowana baza:

    origin/main = ffa4245

Runtime odpowiada 8d58c39.

Przed rozpoczęciem:

1. Wykonać fetch.
2. Zweryfikować aktualny origin/main.
3. Jeżeli baza się zmieniła, sprawdzić wpływ nowych zmian na plan.
4. Utworzyć osobny worktree `.worktrees/511-batch-propagation`.
5. Nie modyfikować innych worktree ani niezwiązanych zmian.
6. Nie wykonywać niezwiązanych refaktoryzacji.

Pełna kampania benchmarkowa pozostaje w #503.

## 3. Kontekst i problem

#501/M9d umożliwia stałokosztowe dowodzenie bezpośredniego zewnętrznego roota:

    strong_count(v) > internal_max(v)

Mechanizm ten rozwiązał większość wcześniejszych problemów związanych z kwadratową budową grafu.

Nie rozwiązuje jednak adaptive_fanout, ponieważ:

- część kandydatów posiada bezpośredni zewnętrzny root;
- pozostałe żywe areny są osiągalne z tych kandydatów;
- ich własne liczniki nie pozwalają udowodnić bezpośredniego roota;
- nawet jeden nierozstrzygnięty kandydat może wymusić kosztowną budowę dużego domknięcia.

Prototyp #511 wykazał:

- adaptive_fanout N=3000: redukcja liczby analiz z około 3000 do 1;
- adaptive_fanout N=100 000: czas wykonania około 0,2–0,45 s;
- brak różnic wykrytych przez Full oracle.

Wyniki prototypu stanowią uzasadnienie dalszej implementacji, ale nie zastępują końcowej weryfikacji produkcyjnego kodu.

## 4. Zakres architektoniczny

Zmiana powinna mieścić się przede wszystkim w:

    crates/bork_runtime/src/arena/policy.rs

oraz w istniejących mechanizmach:

- Membership;
- trace/for_each_lease;
- telemetry;
- benchmark harness.

Dokładny zakres zmian ustalić po audycie istniejącego kodu.

Nie zmieniać:

- ABI;
- ArenaControl;
- strong_count;
- internal_max;
- zasad aktualizacji referencji;
- algorytmu SCC;
- semantyki kolektora;
- kompilatora produkcyjnego.

Nie wprowadzać:

- reverse edges;
- trwałych świadków osiągalności;
- dodatkowych struktur per arena;
- nowych lookupów w store, retain i release;
- nowych globalnych blokad;
- dodatkowej alokacji wektora lub mapy dla propagacji.

## 5. Model formalny

W stabilnym safepoincie:

D — zbiór żywych w sensie stanu runtime aren dynamicznych należących do domeny kolektora.

B — zbiór kandydatów znajdujących się w bieżącym batchu i nadal należących do D.

S(v) — strong_count areny v.

U(v) — internal_max areny v.

R — podzbiór B, dla którego istnieje bezpośredni świadek zewnętrznego roota:

    S(v) > U(v)

P — zbiór kandydatów, których osiągalność z prawdziwego roota została udowodniona przez bezpośredni świadek lub propagację.

Początkowo:

    P = R

Jeżeli istnieją:

    u ∈ P
    v ∈ B

oraz prawdziwa liczona krawędź:

    u -> v

można dodać v do P.

Ważne:

Stan ArenaState::Alive nie oznacza automatycznie osiągalności z prawdziwego roota.

Należy rozróżniać:

- istniejący control block żywej areny;
- arenę semantycznie żywą, osiągalną z roota;
- residual garbage, które nie zostało jeszcze odzyskane.

Propagacja dotyczy wyłącznie dowiedzionej osiągalności.

## 6. Dowód poprawności

### 6.1. Lemat B — propagacja żywotności

Każda arena należąca do P jest osiągalna z prawdziwego zewnętrznego roota.

Dowód przez indukcję po kolejności dodawania aren do P.

Baza:

Każda arena v należąca do R posiada prawdziwy zewnętrzny root na podstawie Lematu W z RFC 0008 §9.7.

Krok indukcyjny:

Jeżeli u jest osiągalna z prawdziwego roota i posiada prawdziwy liczony lease prowadzący do v, to v jest osiągalna z tego samego roota.

Na podstawie TE+ i istniejącego kontraktu trace, analizowana krawędź odpowiada rzeczywistemu liczonemu lease'owi.

W konsekwencji każde rozszerzenie P zachowuje jego poprawność.

### 6.2. Spójność obserwacji

Bezpośrednie świadki i krawędzie należy obserwować w jednym stabilnym stanie domeny.

Wymagania:

- stabilny tracked safepoint;
- istniejący kontrakt izolacji runtime;
- spójny odczyt liczników i aktualnych rejestrów;
- brak mutacji pomiędzy dowiedzeniem żywotności u a wykorzystaniem krawędzi u -> v.

Zweryfikować, że używane funkcje trace nie wykonują operacji naruszających ten kontrakt.

Nie dodawać nowych mechanizmów synchronizacji, jeżeli istniejące gwarancje są wystarczające.

### 6.3. Lemat przerwania

Dowód indukcyjny obowiązuje dla każdego prefiksu propagacji.

Zatrzymanie algorytmu z powodu:

- wyczerpania budżetu;
- nieobsługiwanego typu glue;
- braku dalszych krawędzi;
- braku kandydatów możliwych do dowiedzenia;

może wyłącznie zmniejszyć P względem pełnego wyniku propagacji.

Nie powoduje błędnego dowiedzenia żywotności.

### 6.4. Zachowanie CI

Każda arena należąca do P jest żywa.

Z Lematu P z RFC 0008 §9.7 wynika, że usunięcie takich kandydatów zachowuje CI.

Po propagacji:

    remaining = B \ P

Z Theorem R wynika, że standardowa analiza remaining znajduje ten sam zbiór residual garbage co dotychczasowa analiza B.

Nie wolno modyfikować sposobu odejmowania internal counts ani obliczania boundary roots w normalnej analizie pozostałych kandydatów.

### 6.5. Całkowicie przycięty batch

Jeżeli:

    B \ P = ∅

to przy zachowanym CI:

    ResidualGarbage = ∅

Generacja może zostać rozliczona zgodnie z istniejącym mechanizmem PrunedNoop.

Nie tworzyć nowego certyfikatu M9c dla generacji, która nie wykonała analizy.

Częściowo przycięty batch może certyfikować wyłącznie zgodnie z istniejącym kontraktem M9d i Theorem R.

### 6.6. Utrata roota po propagacji

Dowód P istnieje wyłącznie dla aktualnego safepointu.

Nie jest przechowywany pomiędzy generacjami.

Po pominięciu kandydatów:

- CI nadal zachodzi;
- istniejące E1/E2 utrzymują CI;
- utrata ostatniego rzeczywistego roota ponownie publikuje odpowiednie zdarzenie kwalifikujące;
- standardowa analiza odzyskuje martwe areny w dotychczasowym momencie.

Nie wolno wprowadzać trwałego oznaczenia areny jako żywej.

### 6.7. Kierunek błędu

Brak dowodu dla rzeczywiście żywej areny powoduje wyłącznie wykonanie dodatkowej analizy.

Błędny dowód żywotności może spowodować dodatkową retencję martwego grafu.

Dlatego każdy usunięty kandydat musi posiadać formalnie poprawny świadek.

## 7. Algorytm propagacji

Zmodyfikować TracingT::prune.

### 7.1. Warunki uruchomienia

Propagacja jest możliwa wyłącznie wtedy, gdy:

- działa rc lub rc-hybrid;
- bieżący poll jest tracked poll;
- istniejący certyfikat nie rozstrzygnął generacji;
- nie jest wymagany Full;
- batch zawiera przynajmniej jednego kandydata z bezpośrednim rootem;
- batch zawiera przynajmniej jednego kandydata bez bezpośredniego roota.

Jeżeli wszyscy kandydaci posiadają bezpośrednie rooty, pozostawić dotychczasową szybką ścieżkę M9d.

Jeżeli żaden kandydat nie posiada dowiedzionego roota, nie rozpoczynać propagacji.

### 7.2. Kolejka bez dodatkowych alokacji

Wykorzystać istniejący wektor:

    next.ids

Dowiedzione areny umieszczać w jego początkowym prefiksie.

Utrzymywać dwa indeksy:

    proven_end
    scan_cursor

Znaczenie:

- [0, scan_cursor) — dowiedzione i już eksplorowane;
- [scan_cursor, proven_end) — dowiedzione, oczekujące na eksplorację;
- [proven_end, len) — pozostali kandydaci.

Bezpośrednie rooty tworzą początkowy prefiks.

Po znalezieniu poprawnej krawędzi do nierozstrzygniętego kandydata:

1. Zweryfikować jego aktualną przynależność do batcha.
2. Zweryfikować przynależność do D.
3. Sprawdzić, czy nie został już dowiedziony.
4. Przenieść go na pozycję proven_end.
5. Zwiększyć proven_end.

Każda nowo dowiedziona arena może następnie propagować żywotność na kolejnych kandydatów.

### 7.3. Pseudokod koncepcyjny

    prune(batch):

        roots = partition_direct_roots(batch)

        if roots == 0:
            return existing_fallback

        if all_current_candidates_proven:
            return existing_pruned_noop

        N0 = current_candidates - roots
        budget = 64 + 32 * N0

        proven_end = roots
        scan_cursor = 0

        while scan_cursor < proven_end:

            if budget_exhausted:
                break

            if all_current_candidates_proven:
                break

            u = batch[scan_cursor]
            scan_cursor += 1

            for entry in bounded_registry_scan(u):

                charge_entry_cost_or_skip(entry)

                for counted_edge u -> v:

                    if v is not a current candidate:
                        continue

                    if v is already proven:
                        continue

                    membership.swap(v, proven_end)
                    proven_end += 1

                    if all_current_candidates_proven:
                        stop_if_supported

        remove_only_proven_candidates()

        if no_current_candidates_remain:
            return PrunedNoop

        return existing_analysis_of_remaining_batch

Pseudokod opisuje kontrakt, a nie wymusza konkretnego kształtu funkcji ani dodatkowych struktur.

## 8. Niezmienniki Membership

Dodać istniejącej strukturze Membership operację swap, zachowującą spójność wektora i mapy indeksów.

Wymagania:

1. Każdy identyfikator występuje maksymalnie raz.
2. Indeks zapisany dla identyfikatora wskazuje jego rzeczywiste miejsce w next.ids.
3. Swap aktualizuje obydwa zmienione indeksy.
4. Remove zachowuje istniejące niezmienniki.
5. Każda arena może zostać dodana do dowiedzionego prefiksu najwyżej raz.
6. Każda dowiedziona arena jest eksplorowana najwyżej raz.
7. Sprawdzenie członkostwa wykorzystuje istniejący indeks, bez liniowego wyszukiwania po wektorze.
8. Nie powstaje dodatkowa mapa membership.

Koszt lookup i swap ma pozostać oczekiwanym/amortyzowanym O(1), zgodnie z właściwościami istniejącej struktury.

Nie deklarować gwarantowanego worst-case O(1), jeżeli używana struktura tego nie zapewnia.

Zweryfikować wpływ zmiany kolejności identyfikatorów na:

- kolejność standardowej analizy;
- deterministic behavior;
- ewentualne istniejące gwarancje kolejności destrukcji.

Jeżeli istnieją wymagania semantyczne dotyczące kolejności, zachować je.

Dodać niezależne testy Membership obejmujące swap, insert, remove oraz losowe sekwencje tych operacji.

## 9. Ograniczenie kosztu eksploracji

### 9.1. Budżet

N0 oznacza liczbę kandydatów nadal należących do D, dla których nie istnieje bezpośredni dowiedziony zewnętrzny root.

Budżet generacji:

    limit = 64 + 32 * N0

Stosować bezpieczną arytmetykę bez możliwości przepełnienia.

Przy aktualnym progu Full:

- maksymalny batch dopuszczony do propagacji: 1024;
- propagacja wymaga przynajmniej jednego roota;
- maksymalne N0 = 1023;
- maksymalny budżet = 32 800 jednostek.

Przy batchu zawierającym 1022 bezpośrednio rooted kandydatów i dwóch nierozstrzygniętych:

    limit = 128

### 9.2. Jednostki pracy

Budżet musi uwzględniać rzeczywiście wykonywany traversal.

Rozliczać:

- sprawdzane wpisy rejestru;
- sprawdzane sloty;
- puste sloty;
- wpisy pomijane z powodu braku budżetu;
- niepoliczone referencje;
- krawędzie prowadzące poza batch;
- krawędzie prowadzące do już dowiedzionych kandydatów.

Nie wolno rozliczać wyłącznie znalezionych użytecznych krawędzi.

W przypadku buforów uwzględnić wszystkie sloty, które rzeczywiście mogą zostać odwiedzone.

Koszt:

    max(1, cap)

jest dopuszczalny tylko wtedy, gdy pokrywa cały faktyczny traversal danego rodzaju wpisu.

Jeżeli dany trace wykonuje dodatkowy zmienny koszt, należy go rozliczyć albo pominąć ten rodzaj wpisu.

### 9.3. Pobieranie budżetu

Koszt wpisu pobierać przed rozpoczęciem jego właściwego traversalu.

Jeżeli wpis nie mieści się w pozostałym budżecie:

- nie rozpoczynać jego kosztownego traversalu;
- pobrać koszt sprawdzenia wpisu;
- przejść do następnego wpisu, o ile budżet jeszcze pozwala.

Jeżeli budżet został wyczerpany, zatrzymać skan.

Niedopuszczalne jest:

- przeglądanie całego bufora przed sprawdzeniem budżetu;
- bezpłatne przeglądanie dużej liczby wpisów;
- wykonanie nieograniczonego callbacku i ignorowanie jego wyników po wyczerpaniu limitu;
- wielokrotna eksploracja tego samego dowiedzionego ownera.

### 9.4. Enum glue i inne złożone wpisy

Nie zakładać, że enum glue można zawsze rozliczyć jako jedną jednostkę rzeczywistej pracy.

Statyczne ograniczenie wynikające z typu nie daje wystarczającego, niezależnego od programu ograniczenia kosztu.

Preferowana implementacja pierwszej wersji:

- rozliczać koszt sprawdzenia wpisu enum;
- pominąć jego traversal, jeżeli nie można tanio określić jego bezpiecznego górnego ograniczenia;
- wykonać standardową analizę nierozstrzygniętych kandydatów.

Dopuszczalny wariant alternatywny:

- wykorzystać istniejący mechanizm rzeczywiście przerywalnego traversalu;
- udowodnić, że jego przerwanie zatrzymuje dalszą eksplorację, a nie tylko pomija wyniki callbacków;
- rozliczać każdą wykonywaną jednostkę pracy.

Nie implementować nowych metadanych kompilatora ani nowego ABI dla enum glue wyłącznie w ramach #511.

Jeżeli prosty wariant pomijający enum wystarcza do rozwiązania fanout, pozostawić go jako rozwiązanie docelowe tego issue.

Analogiczną zasadę zastosować do innych rodzajów glue o nieznanym koszcie.

### 9.5. Złożoność

Rozróżnić dwa koszty:

1. Istniejący bezpośredni pruning i partycjonowanie batcha:

       O(|B|)

2. Dodatkowa ograniczona eksploracja:

       O(limit)

przy stałym koszcie obsługiwanej jednostki i właściwościach istniejącego Membership.

Łącznie:

    O(|B| + 64 + 32 * N0)

Nie deklarować twardej gwarancji czasu CPU na podstawie liczby jednostek.

Budżet gwarantuje ograniczenie strukturalnej pracy algorytmu, natomiast rzeczywisty czas zależy również od:

- cache misses;
- layoutu struktur;
- kosztu lookupów;
- procesora;
- implementacji trace.

### 9.6. Koszt zamortyzowany

Jeżeli N0 >= 1:

    64 + 32 * N0 <= 96 * N0

Należy wykazać, że każdemu kandydatowi rozliczanemu w N0 odpowiada zdarzenie kwalifikujące E1/E2 bieżącej generacji.

Sprawdzić:

- deduplikację zdarzeń;
- konsumpcję generacji;
- deferred poll;
- generacje publikowane podczas destruction;
- kandydatów pozostających pomiędzy kolekcjami;
- brak wielokrotnego finansowania propagacji przez to samo zdarzenie.

Dopiero po tym audycie można deklarować zamortyzowane ograniczenie dodatkowej eksploracji do 96 jednostek na zdarzenie.

Jeżeli istnieją wyjątki, odpowiednio doprecyzować dowód i nie przedstawiać mocniejszej gwarancji niż faktycznie osiągana.

## 10. Uzasadnienie stałych 64 i 32

Zachować proponowane wartości jako początkową konfigurację:

    PROPAGATION_BASE_BUDGET = 64
    PROPAGATION_BUDGET_PER_MISS = 32

Prototyp wskazuje, że:

- limit wystarcza dla węzłów z 2 i 22 polami;
- wariant 16 jednostek na kandydata nie wystarczał dla 22 pól przy K=256/WORK=64.

Zweryfikować wartości produkcyjnie na węzłach z:

- 2 polami;
- 22 polami;
- 64 polami.

Nie zwiększać budżetu automatycznie tylko dlatego, że bardzo szerokie węzły nie zostały całkowicie przycięte.

Fallback jest poprawnym, oczekiwanym wynikiem.

Zmiana budżetu wymaga uzasadnienia wynikami i wpływem na najgorszy przypadek.

Nie wprowadzać nowych zmiennych środowiskowych dla stałych.

## 11. Integracja z istniejącą polityką

Zachować bez zmian:

- Forced;
- EAGER;
- ordinary poll;
- tracing;
- decyzję o należnym Full;
- soft cap 1024;
- istniejący budżet rc-hybrid;
- publikację pending;
- rozdział generacji;
- M9c certificate semantics.

Propagacja rozszerza wyłącznie istniejący pruning M9d.

Nie zmienia sposobu rozliczania kolekcji ani standardowych analiz.

Full wymagany przez dotychczasową politykę nie może zostać anulowany przez #511.

Nie zmieniać istniejących wyjątków wynikających z poprawnego certyfikatu M9c.

## 12. RFC

Przed kodem produkcyjnym przygotować osobny commit dokumentacyjny RFC 0008.

Uzupełnić:

- §9.7: Lemat B;
- zachowanie CI;
- możliwość bezpiecznego przerwania;
- utratę roota;
- ograniczenie propagacji do bieżącego batcha;
- spójność obserwacji;
- budżet strukturalnej pracy;
- ograniczenia dotyczące enum glue;
- zasady Membership;
- brak trwałego świadka;
- integrację z Full i M9c;
- telemetrię;
- §9.2, krok 8.

Sprawdzić aktualną numerację RFC przed edycją.

RFC powinno jasno odróżniać formalne gwarancje od wyników empirycznych.

## 13. Testy — najpierw testy, następnie kod

### 13.1. Podstawowa propagacja

Dodać testy:

- łańcuch kandydatów z jednym bezpośrednim rootem;
- różne kolejności kandydatów w batchu;
- propagacja wielokrokowa;
- wiele niezależnych rootów;
- wiele ścieżek do tego samego kandydata;
- diamentowy graf zależności;
- cykl z poprawną ścieżką od roota;
- mieszany batch żywych i martwych aren.

Jeżeli wszystkie areny zostaną poprawnie dowiedzione, oczekiwany jest PrunedNoop.

### 13.2. Przypadki negatywne

Dodać testy:

- martwa para obok żywego łańcucha;
- martwy SCC bez zewnętrznego roota;
- batch bez żadnego bezpośredniego roota;
- root poza batchem;
- ścieżka przechodząca przez arenę spoza batcha;
- krawędź prowadząca do areny, która nie jest kandydatem;
- kandydat, który nie należy już do D.

Propagacja nie może dowodzić żywotności na podstawie samego dodatniego RC ani przechodzić niejawnie przez areny spoza batcha.

### 13.3. Budżet

Dodać testy:

- szeroki bufor przekraczający pozostały budżet;
- wiele szerokich buforów;
- wiele wpisów rejestru;
- puste wpisy i puste sloty;
- dużo krawędzi poza batchem;
- wiele krawędzi do już dowiedzionych aren;
- szeroki enum lub złożony wpis glue;
- limit wyczerpany w połowie propagacji;
- wyczerpanie limitu podczas bezskutecznego skanu;
- dopuszczalny batch tuż poniżej progu Full.

Testy muszą wykazać, że:

    scanned_units <= limit

oraz że kosztowny traversal nie został rozpoczęty mimo braku budżetu.

Nie wystarczy sprawdzić wyłącznie końcowej wartości licznika.

### 13.4. Generacje i utrata roota

Dodać testy:

- utrata ostatniego roota po PrunedNoop;
- kolejne generacje po częściowym pruningu;
- utrata roota w łańcuchu po propagacji;
- E1 po rozstrzygnięciu generacji;
- E2 po rozstrzygnięciu generacji;
- ponowne zakwalifikowanie wcześniej przyciętej areny;
- odzyskanie martwego cyklu w tym samym safepoincie co baseline.

### 13.5. Polityki

Sprawdzić:

- rc;
- rc-hybrid;
- tracing bez zmian;
- ordinary poll bez zmian;
- Forced bez zmian;
- EAGER bez zmian;
- należny Full z powodu soft cap;
- należny Full z powodu przekroczenia budżetu hybrid;
- współpracę z ważnym certyfikatem M9c;
- częściowo przycięty batch wydający poprawny certyfikat;
- całkowicie przycięty batch niewydający certyfikatu.

### 13.6. Istniejące testy zmieniające ścieżkę wykonania

Przebudować pięć testów wskazanych przez prototyp:

prune_tests:

- a_dynamic_holder_proves_nothing
- certificates_come_only_from_an_analysis

memo_tests:

- an_empty_batch_may_certify_and_be_settled
- a_no_op_leaves_the_hybrid_budget_and_the_next_analysis_is_full
- the_oracle_aborts_on_a_false_hit_and_on_a_lost_arena

Nie wystarczy zmienić oczekiwany Outcome z Collected(0) na PrunedNoop.

Każdy test musi nadal weryfikować swój pierwotny kontrakt.

Preferować:

- zmianę kształtu fixture, aby nadal docierała do odpowiedniej ścieżki;
- niezależne testy nowego PrunedNoop;
- testowy hook wyłączający propagację, jeżeli jest to uzasadnione izolacją testowanego mechanizmu.

Nie osłabiać istniejących testów certyfikatów, Full ani oracle.

## 14. Full oracle i walidacja dowodów

Rozszerzyć istniejący Full oracle.

Przed usunięciem kandydatów z batcha, w test/debug-runtime, sprawdzić:

    P ∩ FullGarbage = ∅

Walidacja ma obejmować:

- bezpośrednio dowiedzione rooty;
- kandydatów dowiedzionych przez propagację;
- częściowo przycięte batche;
- całkowicie przycięte batche.

Powód:

Porównanie samego końcowego garbage set może nie wykryć błędnie przyciętego martwego kandydata, jeżeli inny seed nadal pokrywa tę samą arenę.

Oracle powinien weryfikować zarówno:

1. Poprawność każdego dowodu żywotności.
2. Równoważność końcowego zbioru odzyskiwanych aren.

Korzystać z istniejących niezależnych mechanizmów oracle.

Nie obliczać oczekiwanego wyniku tym samym algorytmem propagacji.

Walidacja musi być całkowicie usunięta z release runtime.

Jeżeli istnieją testy celowo łamiące CI lub E1/E2, jawnie uwzględnić kontrakt istniejącego mechanizmu pomijania oracle i nie osłabiać kontroli w poprawnych stanach.

## 15. Differential testing

Rozszerzyć istniejące porównanie zwykłego poll z tracked poll.

Zachować dotychczasowe konfiguracje oraz co najmniej 60 ziaren losowego generatora.

Porównywać:

- baseline;
- M9d bez nowej propagacji, jeżeli istnieje odpowiedni testowy mechanizm;
- M9d + #511.

Wymagać:

- identycznego zbioru odzyskiwanych aren po każdym poll;
- identycznego momentu odzyskania;
- zgodności pending i generacji;
- braku utraty kandydatów;
- braku dodatkowej retencji;
- poprawnych certyfikatów;
- zachowania kontraktu polityki.

Zbiorczy lub dedykowany przebieg musi potwierdzić:

    propagated_seeds > 0

żeby testy nie przechodziły całkowicie bez rzeczywistego wykorzystania nowej optymalizacji.

Nie wymagać trafienia propagacji dla każdego losowego ziarna, jeśli dany workload nie tworzy odpowiedniego kształtu.

## 16. Mutation testing

Wykonać celowane mutacje:

1. Rozpoczęcie propagacji od kandydata bez dowiedzionego roota.
2. Pominięcie sprawdzenia członkostwa celu w batchu.
3. Wielokrotne dodanie tego samego kandydata.
4. Nieaktualny indeks po Membership::swap.
5. Pominięcie limitu szerokiego bufora.
6. Darmowe przeglądanie rejestru.
7. Rozpoczęcie kosztownego traversalu przed pobraniem budżetu.
8. Błędne rozliczenie settles.
9. Pominięcie wymaganego Full.
10. Błędny świadek pokrywany również przez innego kandydata.

Każda mutacja musi zostać wykryta przez odpowiadający jej test, niezmiennik lub oracle.

Jeżeli część przypadków jest równoważna istniejącym mutacjom, nie powielać niepotrzebnie całej kampanii, ale zachować pokrycie wszystkich wymienionych klas błędów.

Mutacje nie mogą pozostawać w kodzie produkcyjnym.

## 17. Test skompilowanego programu

Dodać test w:

    tests/trigger_safepoint.rs

Scenariusz:

- budowa listy lub grafu typu fanout;
- jedna zmienna utrzymująca aktualny zewnętrzny root;
- kolejne rooty przenoszone podczas budowy;
- stabilne safepointy;
- rzeczywisty wygenerowany kod Borka.

Sprawdzić:

- poprawny wynik programu;
- odzyskiwanie wszystkich martwych aren;
- wykorzystanie propagacji;
- brak liniowego wzrostu liczby analiz dla reprezentatywnych konfiguracji;
- zachowanie dotychczasowej semantyki.

Nie zakładać bezwarunkowo stałej liczby analiz dla wszystkich możliwych K/WORK i kształtów grafów.

Test ma weryfikować konkretny kontrakt badanego workloadu.

## 18. Telemetria

Rozszerzyć istniejącą linię:

    bork gc prune:

o co najmniej:

    propagated_seeds
    scanned_units

Preferowane dodatkowe pole:

    propagation_generations

Jeżeli jego koszt jest pomijalny, umożliwi dokładne rozliczenie uruchomień propagacji.

Zachować istniejące:

- original_seeds;
- checked_seeds;
- hits;
- misses;
- unknown;
- remaining_seeds;
- resolved_generations;
- executed_analyses;
- prune_ns;
- prune_max_ns.

Zmienić odpowiednie równania:

    pruned_seeds = hits + propagated_seeds

    remaining_seeds = original_seeds - pruned_seeds

    propagated_seeds <= misses

    checked_seeds = hits + misses

    unknown <= misses

Dla liczników kumulatywnych:

    scanned_units <=
        64 * propagation_generations
        + 32 * propagated_budget_misses

Jeżeli nie jest przechowywana osobna suma N0 dla rzeczywiście uruchomionych propagacji, dopuszczalne jest konserwatywne słabsze ograniczenie:

    scanned_units <=
        64 * resolved_generations
        + 32 * misses

Należy udokumentować różnicę między:

- ścisłym rozliczeniem budżetu pojedynczej generacji;
- konserwatywnym równaniem kumulatywnej telemetrii.

Najważniejszy limit sprawdzać per generacja, nie tylko na agregatach.

Nie zmieniać znaczenia hits: nadal są to bezpośrednie świadki M9d.

prune_ns i prune_max_ns powinny obejmować istniejący pruning oraz nową propagację zgodnie z ich dotychczasowym kontraktem czasowym.

Nie wykonywać dodatkowych odczytów zegara przy timing=0.

## 19. Harness

Zaktualizować:

- tools/bench_adaptive_helper.py;
- tools/test_bench_adaptive_helper.py;
- odpowiednie parsery;
- validate_memo;
- check_stable;
- dokumentację raportów.

Podnieść schema do 7, jeżeli jest to nadal następna dostępna wersja.

Zachować kompatybilność odczytu historycznych artefaktów M9.

W szczególności:

- stare wiersze bez propagated_seeds i scanned_units nadal przechodzą właściwą historyczną walidację;
- nowe wiersze schema 7 wymagają nowych pól;
- brakujące pola w nowych raportach nie są automatycznie uznawane za wartości zerowe;
- nie wolno po cichu akceptować niekompletnej nowej telemetrii.

Dodać negatywne testy błędnych równań, przekroczonego budżetu i brakujących pól.

## 20. Pomiary celowane

Nie wykonywać pełnej kampanii M9.

### 20.1. Główny workload

adaptive_fanout:

    N = 1000
    N = 3000
    N = 10 000
    N = 100 000

Konfiguracje:

    K=1, WORK=0
    K=256, WORK=64

Polityki:

- rc;
- rc-hybrid.

Podstawowe cele:

- empiryczne potwierdzenie liniowego skalowania;
- istotna redukcja liczby analiz;
- redukcja visited members/edges;
- przejście czterech wcześniejszych komórek R kończących się timeoutem, odnosząc się do obu allocatorów i obu polityk;
- limit czasu 20 s dla docelowych komórek.

Nie utożsamiać liniowej liczby nowych operacji pruningu z liniową złożonością całego programu bez potwierdzenia pomiarami.

### 20.2. Szerokość węzłów

Potwierdzić skuteczność i koszt dla węzłów:

- 2 pola;
- 22 pola;
- 64 pola.

Raportować:

- liczbę bezpośrednich trafień;
- propagated_seeds;
- scanned_units;
- liczbę analiz;
- skuteczność przycięcia;
- występowanie fallbacku.

Fallback dla szerokich węzłów jest dopuszczalny.

### 20.3. Najgorszy przypadek

Przygotować batch tuż poniżej progu 1024, zawierający:

- wielu dowiedzionych kandydatów;
- szerokie wpisy;
- niewielką liczbę nierozstrzygniętych kandydatów;
- przypadek skutecznej propagacji;
- przypadek całkowicie nieskutecznej propagacji.

Mierzyć:

- prune_ns;
- prune_max_ns;
- czas pojedynczej generacji;
- p95/p99, jeżeli istnieją odpowiednie dane;
- scanned_units;
- dodatkowy koszt względem M9d;
- całkowitą pracę kolektora.

### 20.4. Interpretacja bramki 2x

Wzrost samego kosztu pruningu powyżej 2x względem M9d traktować jako próg ostrzegawczy wymagający wyjaśnienia, a nie automatyczny REJECT.

Rozróżnić:

A. Skuteczna propagacja:

Oceniać całkowite oszczędności po uwzględnieniu unikniętej analizy.

B. Nieskuteczna propagacja:

Oceniać koszt dodatkowej pracy, throughput oraz maksymalne opóźnienie.

W obu przypadkach wymagane jest bezwzględne przestrzeganie strukturalnego budżetu.

Jeżeli koszt nieudanego skanu jest nieakceptowalny, zatrzymać implementację i przedstawić propozycję zmniejszenia budżetu lub ograniczenia warunków uruchomienia.

Nie podnosić arbitralnie limitów wyłącznie w celu poprawienia benchmarku fanout.

### 20.5. A/B gorących ścieżek

Porównanie względem runtime 8d58c39 odpowiadającego ffa4245 lub aktualnej zweryfikowanej bazy.

Dotychczasowe bramki:

- Off;
- pre-gate;
- próg 3%.

Workloady:

- op_ref_update;
- op_ref_pop;
- arena_baseline.

Wykonać 21 par porównawczych zgodnie z istniejącym harness.

Jeżeli istniejący mechanizm A/B pozwala wiarygodnie rozstrzygnąć wynik wcześniej, nie wykonywać niepotrzebnych dodatkowych pomiarów poza uzgodnionym kontraktem.

### 20.6. Koszt nieskutecznej propagacji

Osobne A/B pod rc:

- adaptive_churn;
- op_ref_update;
- adaptive_churn_noalloc.

adaptive_churn posiada już dodatkowy koszt około 2,4% związany z #509.

#511 nie może wprowadzić kolejnej potwierdzonej regresji przekraczającej 3% względem bezpośredniej bazy.

Jeżeli wynik jest zaszumiony:

- wykonać celowane powtórzenie;
- uwzględnić istniejący problem layoutu kodu;
- oznaczyć UNRESOLVED, jeśli wynik pozostaje nierozstrzygnięty.

Nie uznawać regresji za efekt layoutu bez dowodu.

Nie dodawać produkcyjnego paddingu ani sztucznych zmian alignmentu wyłącznie w celu poprawienia benchmarku.

## 21. Organizacja testów i benchmarków

Lokalnie wykonywać tylko testy celowane, z ograniczeniem równoległości -j1.

Zakres:

- runtime release;
- runtime debug;
- debug-runtime;
- Full oracle;
- testy lease/audit;
- testy Membership;
- testy budżetu;
- differential testing;
- safepointy;
- placement, jeżeli dotyczy;
- test skompilowanego programu;
- testy telemetry i harness.

Szerszą regresję pozostawić CI.

NIE URUCHAMIAĆ:

- pełnego smoke 256 komórek;
- pełnego accept --runs 5;
- pełnej kampanii M8/M9;
- pełnej kalibracji;
- wielogodzinnych benchmarków nienależących bezpośrednio do #511.

Nie powtarzać całej kampanii po każdym fixie.

Pełna formalna akceptacja wydajnościowa zostaje w #503.

## 22. Raport końcowy

Zaktualizować:

    docs/mir/adaptive-benchmark.md

Zapisać artefakty w:

    docs/mir/data/511/

Raport powinien zawierać:

1. SHA bazy i finalnego runtime.
2. SHA256 użytych artefaktów.
3. Konfigurację maszyny i warunki pomiaru.
4. Wyniki prototypu i produkcyjnej implementacji.
5. Dowód poprawności i ograniczenia.
6. Wyniki adaptive_fanout.
7. Wyniki skalowania.
8. Wyniki szerokich węzłów.
9. Wyniki najgorszego przypadku.
10. Koszt skutecznej i nieskutecznej propagacji.
11. Wyniki A/B Off i pre-gate.
12. Wyniki adaptive_churn.
13. Liczbę bezpośrednich i propagowanych świadków.
14. scanned_units i skuteczność wykorzystania budżetu.
15. Wyniki testów i mutation testing.
16. Pozostałe ograniczenia.
17. Wyniki BLOCKED/NOT_RUN/UNRESOLVED.
18. Rekomendację KEEP/REWORK/REJECT.

Nie przedstawiać wyników prototypu jako finalnych pomiarów produkcyjnych.

Jeżeli po pomiarach zmieni się produkcyjny runtime, powtórzyć tylko pomiary i testy rzeczywiście dotknięte zmianą.

## 23. Kryteria akceptacji

### Poprawność — obowiązkowe

- Każdy propagowany świadek jest poprawny.
- Lemat B posiada pełny dowód.
- Zachowane CI i Theorem R.
- Identyczny zbiór odzyskiwanych aren.
- Identyczny moment odzyskania.
- Brak dodatkowej retencji.
- Brak utraty kandydatów.
- Zachowane wymagane Full.
- Poprawne generacje i E1/E2.
- Poprawna współpraca z M9c.
- Przechodzące Full oracle i differential testing.
- Bezpieczny fallback po wyczerpaniu budżetu.
- Spójność Membership po każdej operacji.

### Koszt — obowiązkowe

- Rzeczywista eksploracja jest ograniczona budżetem.
- Brak nieograniczonego enum glue.
- Brak darmowego traversalu rejestrów lub buforów.
- Każda dowiedziona arena eksplorowana najwyżej raz.
- Brak dodatkowego kosztu w store, retain i release.
- Brak zwiększenia ArenaControl.
- Brak reverse edges.
- Brak nowych produkcyjnych struktur per arena.
- Brak dodatkowych alokacji struktur propagacji.

### Wydajność

- adaptive_fanout skaluje się liniowo w reprezentatywnych konfiguracjach.
- Cztery wcześniejsze problematyczne komórki R przechodzą.
- Znacząca redukcja pracy kolektora.
- Brak nowej potwierdzonej regresji przekraczającej istniejące bramki.
- Udokumentowany koszt nieudanej propagacji.
- Zachowana skuteczność M9d.

### Dokumentacja

- Zaktualizowany RFC 0008.
- Uzupełniona telemetria.
- Poprawny harness i historyczna kompatybilność.
- Raport wyników finalnego runtime.
- Jawnie opisane ograniczenia.

## 24. Decyzja KEEP/REWORK/REJECT

KEEP:

- wszystkie dowody poprawności spełnione;
- testy przechodzą;
- fanout osiąga założony zysk;
- nie ma niedopuszczalnych regresji;
- budżet rzeczywiście ogranicza eksplorację.

REWORK:

- poprawność jest zachowana, ale koszt nieudanej propagacji jest zbyt wysoki;
- konieczna jest korekta budżetu;
- istnieją niekompletne dowody dotyczące Membership lub traversalu;
- benchmarki pozostają nierozstrzygnięte w istotnych miejscach.

REJECT:

- nie da się udowodnić poprawności w istniejącym modelu;
- optymalizacja wymaga kosztownych struktur na gorących ścieżkach;
- rzeczywisty zysk nie uzasadnia kosztu.

Nie wdrażać rozwiązania na siłę wyłącznie dlatego, że prototyp uzyskał dobry wynik.

## 25. Poza zakresem

- Dynamiczny Vec przy K=1/WORK=0 — osobne issue #512.
- Świadkowie przechowywani między generacjami.
- Cache świadków.
- Propagacja przez areny spoza batcha.
- Closure pruning podczas standardowej analizy.
- Reverse edges.
- Zmiana ArenaControl.
- Zmiany store, retain i release.
- Zmiana algorytmu SCC.
- Nowe ABI dla enum glue.
- Zmiana domyślnych K/WORK.
- Pełna kampania benchmarkowa — #503.

## 26. Kolejność implementacji

M1 — RFC, dowody i audyt kosztu.

M2 — testy Membership oraz propagacji.

M3 — implementacja ograniczonego skanu i PrunedNoop.

M4 — Full oracle, differential testing i testy mutacyjne.

M5 — telemetria, harness i skompilowany workload.

M6 — celowane A/B, skalowanie i raport.

M7 — PR oraz finalna rekomendacja.

Merge wyłącznie po akceptacji właściciela projektu.

## 27. Oczekiwany rezultat

Po #511 runtime Borka powinien stosować kolejno:

1. Istniejący reference counting.
2. Certyfikaty M9c.
3. Bezpośrednie świadki roota M9d.
4. Ograniczoną propagację żywotności w obrębie batcha.
5. Standardową analizę nierozstrzygniętych kandydatów.
6. Full zgodnie z istniejącą polityką.

Celem nie jest zastąpienie kolektora nowym algorytmem.

Celem jest maksymalne ograniczenie liczby przypadków, w których kosztowna analiza grafu jest w ogóle konieczna, przy zachowaniu formalnej poprawności i ograniczonego kosztu optymalizacji.
