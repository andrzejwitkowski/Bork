# Bork #426 — Lease Verifier Implementation Plan · rewizja 2

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Weryfikator ma przepuszczać udowodnione przepływy przez wywołania i pętle, odróżniać klon od zmiany właściciela i nadal odrzucać relokację bez dowodu zgodności aren.

**Architecture:** Rozszerzamy istniejącą analizę przepływu w `mir::lease` i jej `Summaries`, nie tworzymy drugiego planera. Własność i kolejność trzeba udowodnić na każdej ścieżce; dla możliwych celów, aliasów i skutków wystarczy jedna ścieżka. Nie zmieniamy ABI, układu `RefHandle`/`Buf`, polityki GC ani publicznej dostępności `unsafe`.

**Tech Stack:** Rust 2021, MIR Borka po monomorfizacji, Cargo, LLVM 23 + clang przy testach wykonaniowych, `bork_runtime` z audytem dzierżaw.

---

**Baza:** [zdalny `main` • `a5002603cb18b69ba56033f198a3c7bff3d2c71c`](https://github.com/andrzejwitkowski/Bork/commit/a5002603cb18b69ba56033f198a3c7bff3d2c71c), 16 grudnia 2026, już po #464. Numery linii odnoszą się do tego SHA. **Zakres:** [#426](https://github.com/andrzejwitkowski/Bork/issues/426), pięć kryteriów przeniesionych z [#412](https://github.com/andrzejwitkowski/Bork/issues/412). To plan, nie raport z wdrożenia.

**Kolejność: A → B → C → D.** Rewizja 2 zachowuje A bez zmian. B zaczyna od argumentów i `None`; osobny test ochrony przy kolekcji poprzedza `FreshFree`. C rozlicza stare kopie pola również przez wrapper oraz odróżnia wzrost od zapisu przy `Empty`. D zaczyna się pomiarami i decyzją o semantyce, nie zmianą kodu.

## Decyzja i kolejność

Zacząć od pętli: jest mały, publiczny program, który wywołuje błąd kompilatora bez użycia `unsafe`. Następnie naprawić zwracane uchwyty. Dopiero potem dodać kontrakty buforów, bo uznanie właściciela bez przeniesienia skutków `grow` pozwoliłoby ponownie użyć starego bufora. Porównywanie właściciela `Clone` wymaga osobnego przeglądu semantyki wiązań `when`.

| PR | Kryterium #426 | Wynik wymagany do scalenia |
|---|---|---|
| A | 4 — kolejność w pętlach | Zagnieżdżona konstrukcja w pętli przechodzi; nowa instancja nie dziedziczy relacji po starej. |
| B | 1 — wynik `Ref` / `ArenaRef` | B1: argument albo `None`. B2: `FreshFree` dopiero po teście dowodzącym, że nie daje dodatkowego korzenia w punkcie kolekcji. |
| C | 1 i 3 — `Buf` / `SegBuf` | `Strict` wygrywa z `AllowEmpty`. Relokacja przez pole lub argument unieważnia stare kopie także po powrocie z wrappera. Surowa relokacja między właścicielami pozostaje **docelowo zabroniona**. |
| D | 2 — `Clone` | D0: zapisać pomiary i rozstrzygnąć rodzaj każdego wiązania. D1–D2: negatywy i zmiany wyłącznie na podstawie tej decyzji. |
| A–D | 5 — dowody | Do każdego PR-a dopisać wyniki dla jego kryterium. W C dołożyć testy RC przy wzroście. Na końcowym SHA powtórzyć całą walidację i rozliczyć wszystkie pięć punktów. |

Nie ma potrzeby wdrażać nowej operacji transferu między arenami: #426.3 dopuszcza statyczne odrzucenie, a dla pojedynczych uchwytów istnieją `Store` i `Rehome`. Nie wolno tego zakazu rozszerzyć na prawidłowy `promote`, który przepisuje elementy zgodnie z protokołem. Większa analiza tożsamości obiektów z #459 jest poza zakresem.

## Co potwierdzono przed implementacją

| Sprawdzenie na `a500260` | Wynik | Co z niego wynika |
|---|---|---|
| `loop_root.bork` / `loop_control.bork` | `--dump-arenas`: 0/0. `build --emit-mir`: **101/0**. | `Holder(Kid(i))` traci dowód I1 dla `RegisterStrongRoot`; oddzielna konstrukcja `Kid` nie wymaga tej krawędzi. |
| `relay.bork`, `relay_ref.bork` / `relay_control.bork` | `--dump-arenas`: 0. `build --emit-mir`: **101, 101 / 0**. | Marker ma własną arenę scoped. Wynik funkcji to ten sam cel co jej argument, a `Conf` przypisuje mu również możliwość wskazywania na Marker. |
| `buf.bork`, `seg.bork`, `slot_ref_live.bork`, `slot_adap_live.bork`, `forward.bork` | Pełny `verify_executable_with` w procesie: odpowiednio **T1: BufGrow / SegGrow / SlotStore / SlotStore / BufGrow**. `read.bork`: bez błędów. | Podanie bufora do `cap()` już działa. Brakuje dowodu tam, gdzie operacja zależy od właściciela. Publiczny CLI odrzuca `unsafe` wcześniej — to nie jest test T1. |
| `direct_clone.bork` i `nested_clone.bork` | Oba źródła przechodzą. Po skróceniu w pamięci `Clone → temp → move do b` do `Clone → b` weryfikator nadal akceptuje **r0→r0 i r0→r1**. | Sama różnica regionów nie rozstrzyga, czy zmienił się właściciel. Nie uznajemy drugiego wyniku za błąd bez D0. |
| Sześć `counts*.bork` | Wszystkie przechodzą `--emit-mir`. | Można badać `Strong`, `Weak`, `Back` na publicznych `Vec` i `SegVec`. Kodów wyjścia programów ani liczników runtime jeszcze nie zmierzono. |
| `field_grow_direct` oraz `field_grow_wrapper` vs `field_read_direct` i `field_read_wrapper` | Na bazie wszystkie cztery przechodzą `verify_executable_with` bez diagnozy. | Przy wzroście weryfikator nie rozpoznaje starej kopii `h.buf` w `main`. Kontrola tylko do odczytu ma pozostać czysta. |
| `empty_mixed` i wersja z odwrotną kolejnością gałęzi | Oba warianty: dziś dwa błędy w `H.expand` i `H.write`. | To nie jest dowód, że `Strict` wygrywa. Po zmianie ma pozostać jeden błąd `H.run → H.dispatch`. |
| `fresh_sp` i cztery `clone_{val,when}_{strong,weak}` | Czysty MIR. Próba utraty ochrony po zwolnieniu obserwacji daje SP przy wstawionym punkcie kolekcji. | Jest test ochrony dla B2. Nie wykonano jeszcze pomiarów liczników D0. |
| Testy bazy, 17 targetów bez `codegen` | **1190 zaliczonych, 0 błędów**. `--lib` 959, `executable_gate` 43, `mir_build` 63, `adaptive_publication` 82, `adaptive_analyses` 7, `adaptive_refs` 7, `result_origin` 14, `mir_plan` 1, `safe_ref_managed_field` 5, osiem targetów golden łącznie 9. | To wynik sprzed zmian. Nie zastępuje pełnego przebiegu po zmianach ani testów LLVM. |

**Dwa oddzielne przebiegi testów poza repozytorium.** Pierwotny raport: 43 istniejące testy `executable_gate` przeszły, trzy dodatkowe z §0 odtworzyły I1, Conf i T1. Rewizja 2: ponownie 43/43 istniejących; spośród **12 nowych** z `review-tests.rs` trzy kontrole przeszły, a dziewięć testów wykazało rozbieżność z oczekiwanym zachowaniem. Nie sumuj tych przebiegów z 1190 ani ze sobą — korzystają z tych samych testów bazowych. Liczba 1190 pochodzi z pierwszego przebiegu na tym samym SHA.

Pakiet [426-przypadki-a500260.zip](./426-przypadki-a500260.zip) zawiera 42 wejścia `.bork` (22 `public/`, 20 `verifier/`), wyniki, testy rewizji 2 oraz skrypt D0. `public/` jest dla CLI, `verifier/` tylko dla `check_allowing_unsafe` w testach. Nie kopiuj całego pakietu do korpusu. Do stałych testów wybierz minimalne przypadki i parametryzuj warianty.

## Mapa kodu: wykorzystać, nie odtwarzać

| Miejsce w `main` | Rola |
|---|---|
| `src/mir/lease.rs:43–71,237–310,376–447` | `fixpoint`, stan `S` i `join`. Weryfikacja raportuje błędy dopiero po ustaleniu stanu na wejściu do każdego osiągalnego bloku. |
| `src/mir/lease.rs:497–610,701–806,1361–1404` | #434 i #440: graf bezpośrednich wywołań, składowe silnie spójne (SCC) od funkcji wywoływanych do wywołujących, świeży bufor w arenie argumentu, informacja o braku zapisów do pól. Zachować istniejące testy dla wielu warstw wywołań i permutacji argumentów. |
| `src/mir/lease/storage.rs:80–117,158–190,308–476` | `Fact`, `Store`, `Bufs`: tożsamość pamięci, aliasy, publikacja i relokacja. `same_object` z #440/#460 nie jest równoznaczne z `same_owner`. |
| `src/mir/plan.rs:536,979,1264,1325–1339` | #418: planista wybiera miejsce alokacji. `RetOrigin::Fresh` nie jest dowodem właściciela bufora; planista nie nadaje tej cechy wynikom zarządzanych referencji. Nie duplikować P3. |
| `src/mir/verify.rs:142–153,452–513`, `src/mir/safepoint.rs:214–233` | Zachować reguły typów, lifetime, T1 (transfer), Conf (zasięg), O1 (obserwacja) oraz SP (bezpieczeństwo w punkcie kolekcji). `verify_executable` bez podsumowań pozostaje konserwatywny. |
| `src/mir/emit.rs:18–22`, `src/codegen/llvm/mod.rs:77–89` | Obie ścieżki mają korzystać z tego samego `Summaries::of` i pełnego weryfikatora. Nie zmieniać błędu w ostrzeżenie. |
| `docs/rfcs/0008-adaptive-references.md:252–379,874–906,936–994` | §5.1–5.5 to reguły; §17.A5 i §17.1 zawierają także historyczne ograniczenia. #385, #387, #388, #390 są zamknięte. Nie planować ponownego włączania GC. |

**Podział plików.** Zostawić przepływ i wywołania w `lease.rs`. Nowe reguły wywołań i ich testy umieścić w `src/mir/lease/calls.rs` oraz `src/mir/lease/call_tests.rs` (moduły `mod calls;` / `#[cfg(test)] mod call_tests;`). Użyć istniejącego `Summaries` i istniejącego przebiegu po SCC. Nie dodawać równoległego grafu ani kolejnej analizy aliasów. `lease.rs` ma 3246 wierszy, `buf_tests.rs` 2099 — nie dopisywać tam kolejnego dużego zestawu przypadków.

## 0. Przygotowanie każdego PR-a

- [ ] Pobierz `origin/main`, zapisz SHA bazowe i testowane. Pracuj w czystym checkoutcie; nie resetuj cudzej pracy. Przed eksploracją zainicjalizuj lub zsynchronizuj CodeGraph, następnie odczytaj `AGENTS.md`.

```bash
git fetch origin main
git rev-parse origin/main HEAD
if test -d .codegraph; then codegraph sync; else codegraph init; fi
codegraph node -f src/mir/lease.rs --symbols-only
codegraph query Summaries
git status --short
cat AGENTS.md
```

- [ ] W `tests/common/gate_fixtures.rs` trzymaj wspólne źródła dla `tests/executable_gate.rs` i `tests/executable_gate_emission.rs`. Używaj `assert_clean`, `assert_rejected`, `findings_with`, `assert_emits`, `verify_and_emit`. Sprawdzaj obecność badanej funkcji po monomorfizacji (`body_names`). Brak funkcji to błąd testu.
- [ ] Zacznij od pary różniącej się warunkiem dowodu: poprawny program i przypadek, który trzeba odrzucić. W D najpierw zakończ D0. W C2.1 to brak błędu dla starej kopii daje czerwony test. Zapisz błąd, funkcję i operację po stronie RED. Nie akceptuj błędu parsera, innej funkcji lub innej reguły jako udanego testu negatywnego. W kontroli mutowanego MIR najpierw sprawdź niezmienione ciało. Nie wykonuj błędnego MIR.
- [ ] Każdy etap kończ zielonym testem ukierunkowanym, kontrolą negatywną, mutacją reguły i pełnym przebiegiem z §5 przed wypchnięciem. Nie wprowadzaj testów zależnych od numerów `_7`, `bb2` czy tekstu `print_body`.

### Jak odtworzyć kontrole po review

Do osobnej kopii `tests/common/` rozpakuj katalog `426/`. Na końcu roboczej kopii pliku `tests/executable_gate.rs` dodaj jedną linię: `include!("common/426/review-tests.rs");`. Ten zestaw działa niezależnie od trzech asercji niżej. W tej postaci nie włączaj całości do PR-a A. Skrypt D0 uruchamiaj z archiwum **poza** czystym checkoutem, zgodnie z §D0.

```bash
nice -n 19 cargo test --locked -j1 --test executable_gate -- --test-threads=1
```

Na bazie: 46 zielonych, 9 czerwonych. Kontrole zielone: test SP, brak relokacji przy samym odczycie oraz ponowne wczytanie zapisanego pola. Czerwone: zwrot argumentu lub `None` (1), pominięte skutki przez pole (3), dopuszczalność `Empty` i wymagania przy wywołaniu (5). Po B i C wszystkie 12 nowych testów ma przechodzić. Wyniki D0 są niezależne.

### Pierwsze asercje do przeniesienia do testów

W trakcie prac można umieścić rozpakowany katalog `426/` w `tests/common/` w **roboczej** kopii repozytorium. Te asercje korzystają z istniejących helperów w `tests/executable_gate.rs` i ilustrują oczekiwany wynik po naprawie. Uruchamiaj po jednym teście w odpowiednim PR-ze. Do commita przenieś minimalne źródła do `gate_fixtures.rs`, bez logów i archiwum.

```rust
#[test]
fn ordered_roots_in_each_iteration() {
    assert_clean(include_str!("common/426/public/loop_control.bork"));
    assert_clean(include_str!("common/426/public/loop_root.bork"));
}

#[test]
fn a_relay_does_not_target_an_unrelated_scoped_marker() {
    let src = include_str!("common/426/public/relay.bork");
    assert!(gate_fixtures::body_names(src).iter().any(|n| n == "relay"));
    assert_clean(src);
    assert_clean(include_str!("common/426/public/relay_ref.bork"));
    let hits = findings_with(src, scope_node);
    assert!(hits.iter().any(|m| m.contains("passed to a call")), "{hits:?}");
}

#[test]
fn growth_checks_the_caller_and_consumes_the_old_alias() {
    assert_clean(include_str!("common/426/verifier/buf.bork"));
    assert_clean(include_str!("common/426/verifier/seg.bork"));
    assert_clean(include_str!("common/426/verifier/forward.bork"));
    for src in [include_str!("common/426/verifier/after.bork"),
                include_str!("common/426/verifier/forward_after.bork")] {
        let hits = findings(src);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!(hits[0].starts_with("fn H.run:") && hits[0].contains("relocated"), "{hits:?}");
    }
}
```

Polecenia dla tego kroku (bez LLVM):

```bash
nice -n 19 cargo test --locked -j1 --test executable_gate ordered_roots_in_each_iteration -- --test-threads=1
nice -n 19 cargo test --locked -j1 --test executable_gate a_relay_does_not_target_an_unrelated_scoped_marker -- --test-threads=1
nice -n 19 cargo test --locked -j1 --test executable_gate growth_checks_the_caller_and_consumes_the_old_alias -- --test-threads=1
```

Na bazie każdy filtr ma uruchomić **jeden** czerwony test, odpowiednio I1, Conf i T1. Aby przeprowadzić próbę z załącznikiem, wklej powyższy blok na końcu `tests/executable_gate.rs` w roboczej kopii. Nie włączaj przypadków B i C do PR-a A. Po powiązanym PR-ze oczekuj `1 passed`. W kontroli z `scope_node` sprawdź także, że błąd dotyczy wywołania `relay`, nie dopiero `read`: wyszukaj `TermKind::Call { callee, .. }` o nazwie `relay` i porównaj `VerifyError.block` z numerem tego bloku, przed zamianą błędu na tekst.

## A. Kolejność bieżących instancji aren  ·  #426.4

**Zmiany:** `src/mir/lease.rs:286–293,437–440,1470–1507,1572–1577,1925–1945,2417–2426,2654–2679,2852–2864`; `src/mir/tests.rs:803–827,1214–1237`; oba testy bramki i `tests/common/gate_fixtures.rs`.

- [ ] **RED.** Użyj `loop_root.bork` oraz `loop_control.bork`. W pierwszym programie sprawdź strukturalnie w MIR, że dynamiczna arena `Holder` powstaje przed areną `Kid`, a `RegisterStrongRoot` wskazuje tę parę w tej samej iteracji. To nie jest problem `oid` obiektu z #440.

```bork
class Kid { id: i32 }
class Holder { field: Ref<Kid> }
fun main(): i32 {
    var i = 0
    while (i < 3) {
        val b = Holder(Kid(i))
        val r: Ref<Holder> = b
        i = i + 1
    }
    return i
}
```

- [ ] **Reguła.** `a ∈ older[b]` oznacza, że arena `a` jest starsza od `b` dla ich **obecnych instancji**, nie dla wszystkich wykonań danego miejsca. Zachowaj przecięcie na złączeniach CFG. Przy ponownym utworzeniu usuń poprzednią instancję z obu stron relacji, także gdy powstała tylko na części ścieżek. Schemat aktualizacji faktów:

```rust
st.created.remove(&o);
st.older.remove(&o);
for predecessors in st.older.values_mut() { predecessors.remove(&o); }
// Tylko przy narodzinach, po usunięciu starej instancji:
st.older.insert(o, st.created.clone());
st.created.insert(o);
```

- [ ] Przy `RegionExit` usuń obie strony relacji dla wszystkich kończących się aren. `RegionReset` kończy starą instancję i tworzy nową leksykalną (`crates/bork_runtime/src/arena.rs:1312–1324`); nie odtwarzaj poprzednich dowodów. Nie wyczyść `maybe` globalnie: używa go `join_rooted`. Nie utożsamiaj ponownego utworzenia obiektu z utworzeniem areny.
- [ ] **Odczyt dowodu.** Dla `RegisterStrongRoot` kierunek to `owner < target`; L0 nadal wyklucza `owner == target`. Dla zwykłego `ArenaRef` i wyjątku `Weak` kierunek jest odwrotny. `Ref` adaptacyjny nie dostaje tego wyjątku. `multi` nie może automatycznie odrzucać dwóch udowodnionych bieżących instancji, ale samo usunięcie warunku `multi` jest błędem.
- [ ] Sprawdź tożsamość **przed** spłaszczeniem do `Own`: `ident`/`resolve_cur`, `ref_old` oraz `Root::Old`. Gdy `AnyScoped` rozwija się do wszystkich celów, nie wolno przyznać mu wyjątku na podstawie numeru jednego z nich. Dla starych lub niepoznanych instancji nie korzystaj z nowej relacji. Dotyczy `Create`, `Store`, `Rehome`, `SlotStore` i przechwyceń domknięć. Nie modyfikuj ochrony SP ani znaczenia `Root::Old`.
- [ ] **Testy.** Pozytywy: dwie areny z tej samej iteracji; właściciel sprzed pętli, cel tworzony co iterację; poprawny ponowny `RegionEnter`. Negatywy: kierunek odwrotny, jeden bok złączenia bez dowodu, powtórzenie tylko celu, stary alias po `reset`, pętla zagnieżdżona i `continue`, wsteczny `Ref` liczony. Zachowaj `an_age_proof_does_not_survive_the_arena_instance_it_was_made_for`. Test `creation_order_does_not_survive_a_loop_or_a_region_that_is_entered_again` koduje starą utratę precyzji: rozdziel dwie kontrole `capture_loop` i zmień oczekiwanie tylko tam, gdzie obie instancje są dowiedzione na nowo.
- [ ] **GREEN.** `loop_root` i kontrola: `--emit-mir` 0, emisja LLVM OK, po uruchomieniu kod 3. Mutacje: pominięcie kasowania w każdym zbiorze poprzedników ma zepsuć test starego celu, ponowny globalny zakaz `multi` ma zepsuć pozytyw. Commit: `fix(mir): prove arena order for current loop instances`.

## B. Pochodzenie wyniku `Ref` i `ArenaRef`  ·  #426.1a

**Zmiany:** `src/mir/lease.rs:75–98,460–506,582–604,782–806,1627–1632,1648–1767,1886–1902,2019–2036,2193–2210,2509`; `src/mir/lease/calls.rs`, `src/mir/lease/call_tests.rs`; `src/mir/safepoint.rs:1226–1261` (testy); oba testy bramki. Przy zmianie `Ctx` uwzględnij literały w `lease.rs:3137,3221`.

### B1. Tylko argument albo `None`

- [ ] **RED.** `relay.bork` poniżej. Powtórz dla `Ref<Node>`, nie zmieniając `ArenaRef<Marker>`. Bez rzeczywistej, niezależnej areny scoped brak podsumowania może pozostać niewidoczny. `relay_none` przekazuje `None` jako argument, a **`relay_arg_or_none` ma dwa różne zwroty w ciele funkcji** — potrzebne są oba przypadki.

```bork
class Marker { id: i32 }
class Node { id: i32 }
fun relay(x: ArenaRef<Node>): ArenaRef<Node> { return x }
fun read(x: ArenaRef<Node>): i32 { return if val n = x { n.id } else { 0 } }
fun main(): i32 {
    val m: ArenaRef<Marker> = Marker(3)
    val x: ArenaRef<Node> = Node(7)
    val y = relay(x)
    return read(y)
}
```

- [ ] Rozróżnij **cel** uchwytu od areny, względem której sklasyfikowano uchwyt. W B1 zapisuj w `Summaries` wyłącznie indeksy argumentów, z których może pochodzić niepusty wynik. Pusty zbiór oznacza udowodnione `None` na każdym osiągalnym powrocie; brak wpisu = `unknown`. Zbiór niepusty nie gwarantuje obecności. Nowa alokacja, pole, slot, nieznany zwrot albo brak osiągalnego `Return` nie dają podsumowania B1.

```rust
// Pole Summaries w B1. Indeksy odnoszą się do Call.args, bez hidden.
ref_results: BTreeMap<String, BTreeSet<usize>>,
```

- [ ] W `Tg` rozróżniaj symboliczne źródła `Own::RefArg(i)`, zamiast tracić rozróżnienie w `Own::Foreign`. Taki symbol nie jest dowodem właściciela, rozłączności ani końcem łańcucha `rooted`. `Observe` nie może przepisać go do `f` jako areny obiektu. `Clone`, `MoveOut`, kopia i `Rehome` zachowują możliwe cele, a konwersja wygasłego `Weak` może dać `None`.
- [ ] Na ustalonych stanach `fixpoint` połącz wyniki **wszystkich osiągalnych** powrotów sumą możliwych indeksów. Jedna nieudowodniona ścieżka unieważnia całe podsumowanie. Zachowaj `callee_first_sccs`; dla rekurencji, duplikatu nazwy, `CallClosure`, `ret_borrows`, specjalnej metody kolekcji i niezweryfikowanego ciała pozostań przy dotychczasowym braku dowodu. Nie eksportuj `Local` między funkcjami.
- [ ] W `Ctx::block` przed `kill(dest)` podstaw `op_targets` faktycznych argumentów, również przy `r = f(move r)`. Aktualizuj `refs` i `live` razem, aby `target: unknown()` w `:1765–1767` nie nadpisał dowodu. `carrier` wynika z protokołu zwrotu i ABI, nie z indeksu źródła ani z założenia, że `hidden[0]` to `ResultSink`. Nie osłabiaj `leaves_body`, `ref_old`, `pv` ani kontroli przed `Call`.
- [ ] **GREEN B1.** `relay`, `relay_ref`, `relay2`, `relay_control` i `relay_arg_or_none` mają zwrócić 7, `relay_none` — 0. Dodatkowe kontrole: tylko `None`, wrapper z permutacją parametrów, odwrócona kolejność ciał, jeden nieznany zwrot oraz `scope_node` wymuszający prawdziwy scoped na pierwszym wywołaniu. Zachowaj `a_ref_merged_from_branches_keeps_every_scoped_target` i `an_unidentified_hidden_operand_adds_a_carrier_without_erasing_the_known_ones`. **`fresh.bork` ma na tym etapie pozostać bez podsumowania**; nie wpisuj jego wyniku do zbioru pustego. Commit: `fix(mir): track reference results from arguments or None`.

### B2. `FreshFree` dopiero po osobnej próbie ochrony przez safepoint

- [ ] **Najpierw test, bez zmiany analizy.** `public/fresh_sp.bork` zawiera `make(c: Context): ArenaRef<Node>` zwracające nowy `Node(4)`. `Context` ma pole referencyjne: po #473 wynik managed ref jest oceniany przez `target_pairs` z trackowanego celu (`arg_reach` usunięte) i nie daje automatycznego dowodu ochrony payloadu. Zachowaj to wejście. `a_fresh_return_origin_is_not_a_safepoint_root` z załącznika modyfikuje tylko `main` w pamięci. Sprawdza dwa warianty na krawędzi obecności, z `Summaries::default()` i `Summaries::of`:

| Wariant po `ObservationRegister(obs)` | Wymagany werdykt przed i po B2 |
|---|---|
| `CollectionSafepoint` → odczyt obserwowanego pola | Czysty — aktywna obserwacja chroni payload. |
| `ObservationRelease(obs)` → ten sam `CollectionSafepoint` → ten sam odczyt | `SP: payload handle` przy **dodanym punkcie kolekcji**, nie przy wywołaniu, kontroli typów ani O1. |

- [ ] **Warunek wejścia:** powyższy test musi przejść jeszcze w B1. Na `a500260` sprawdziłem oba warianty. W B2 dodaj osobną asercję w `src/mir/lease/call_tests.rs`, że `Summaries::of` faktycznie wyprowadził `FreshFree` dla `make` z tego samego programu. Bez tej asercji wynik po zmianie może być pozornie zielony, bo wciąż zadziałał fallback.
- [ ] Dopiero teraz rozszerz element zbioru `ref_results` do `enum RefTarget { Arg(usize), FreshFree }`. Wymagaj dowodu alokacji w ciele funkcji w bieżącej, niezakresowej arenie (`ArenaCreateDynamic { scoped: false, .. }`) oraz poprawnego zwrotu przez `Rehome` do `ResultSink`. Sam typ, `RetOrigin::Fresh` albo brak wpisu w `scoped` nie wystarczają.
- [ ] **Granica dowodu:** `FreshFree` mówi tylko, że ten cel nie jest lokalną areną scoped wywołującego. Nie dopisuj `Root::By`, nie zeruj nieznanych `pairs` do `Some(empty)`, nie dodawaj obserwacji i nie usuwaj zależności SP od argumentów ani wcześniejszych instancji. Porównaj `pv`, `rooted`, `ref_old` oraz diagnozy SP z wyłączonym i włączonym podsumowaniem. Wariant ze starym aliasem ma pozostać niechroniony.
- [ ] **GREEN B2.** `fresh.bork` przechodzi `--emit-mir`, emisję i zwraca 4; kontrola z wcześniejszym zwolnieniem obserwacji nadal zgłasza SP. Mutacja utożsamiająca świeżość z ochroną ma złamać tę kontrolę. Nie przechodź do akceptacji B2, jeśli jedyny sukces to brak `Conf`. Commit: `fix(mir): distinguish a fresh free target from proof of protection`.

## C. Bufory: wynik, wymagania i skutki wywołania  ·  #426.1b i #426.3

**Zmiany:** `src/mir/lease.rs:376–386,497–610,730–806,1124–1211,1361–1404,1600–1675,2254–2330,2700–2716,2981–3028`, `src/mir/lease/{calls,call_tests,storage,storage_laws,storage_model,buf_tests}.rs`, `tests/{common/gate_fixtures,executable_gate,executable_gate_emission,mir_build,adaptive_mutations}.rs`. W `src/mir/build/buf.rs:64–67,119–122` i `src/codegen/llvm/buf.rs:154–180` popraw nieaktualne komentarze o „konwencji”, nie zmieniaj ABI ani algorytmu kopiowania.

### C1. Zwrócenie bufora to nie zawsze alokacja

- [ ] **RED.** `forward.bork`: `pass(b)` zwraca `b`, `bufGrow(&t, 2)` w `H.run` traci właściciela. W `forward_after.bork` ostatnia instrukcja czyta `b.cap()` zamiast `c.cap()`; ten wariant ma nadal zgłosić **relokację**, nie brak właściciela.
- [ ] Zastąp `Store::Entry` przez `Entry(usize)` z indeksem parametru w `TermKind::Call.args` (wlicza `this`, pomija `hidden`). To pochodzenie opisu bufora, **nie dowód rozłączności**. Zachowaj reguły `may_alias` i `relocate`: nawet `Entry(0)` i `Entry(1)` mogą oznaczać tę samą pamięć. Uwzględnij wzorce w `storage.rs:80–87,174–184,277–285,431–456`, model konkretny i prawa łączenia.

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BufResult { FreshIn(usize), Forwarded(usize) }
// Dodatkowe asercje w istniejącym teście may_alias:
assert!(may_alias(Store::Entry(0), Store::Entry(1)));
assert!(may_alias(Store::Entry(0), Store::Known(FIELD)));
assert!(!may_alias(Store::Entry(0), Store::Known(BufKey::Site(1))));
```

- [ ] `FreshIn(k)` zachowuje pełny dowód z #434/#440: `single_fresh`, brak publikacji, zużycia i nieśledzonego wycieku, ta sama arena argumentu na wszystkich powrotach. Tylko ta ścieżka tworzy nowe `BufKey::Site(TERM_SITE + bi)`. Dostosuj `named()` i asercje w `buf_tests.rs:157–200` bez obniżania wymagań.
- [ ] `Forwarded(i)` wyłącznie dla zgodnego, żywego `Entry(i)` na wszystkich wyjściach, bez nieśledzonej publikacji lub relokacji. Zachowaj `Fact`, właściciela i aliasy z chwili **przed** wywołaniem: `copied` dla całego lokalnego miejsca (również `Deref`), `loaded` dla śledzonego pola. Nie nadawaj nowego klucza ani świeżości. Uwzględnij `dest == argument` i `Bufs::forget` przy zmianie bazy. Różne wyniki, wcześniejsza instancja, niezidentyfikowany argument czy drugie opublikowanie nie mogą stać się świeżą pamięcią.
- [ ] **GREEN.** Pary: przekazanie bezpośrednie i przez wrapper / stary alias po `grow`, to samo wywołanie w kolejnych iteracjach / odczyt poprzedniego aliasu, kolejna publikacja po `pass` / brak ponownej publikacji. Zachowaj `a_returned_field_is_not_a_fresh_buffer`, `one_result_stored_into_two_objects_is_a_second_publication` i `a_buffer_handed_to_another_function_before_it_is_returned_has_no_summary`. Nie wyłączaj `buf_leaves` dla wszystkich wywołań. Commit: `fix(mir): keep forwarded buffer storage distinct from fresh results`.

### C2. Warunek właściciela i skutki wywołania to dwa osobne fakty

**Zasada:** potwierdzenie, że funkcja może powiększyć bufor, nie potwierdza, że stare kopie są po jej powrocie żywe. W jednym PR-ze wdroż weryfikację warunków **i** przeniesienie skutków na wywołującego. Nie publikuj wersji pośredniej, która tylko wyłącza błąd właściciela.

#### C2.1. Relokacja przez pole — najpierw ten test

- [ ] **RED.** `field_grow_wrapper.bork`: `main` przechowuje `old = h.buf`, wywołuje `via(&h)` i czyta `old.cap()`. `via` przekazuje tylko uchwyt do obiektu; `Holder.visit` wczytuje pole do `b`, wykonuje `this.buf = bufGrow(&b, 2)` i ponownie czyta już nowe pole. Na bazie wszystkie ciała przechodzą weryfikację. To błędna akceptacja starej kopii, a nie brak dowodu właściciela w funkcji wywołanej. **Nie uruchamiaj takiego programu.**

```bork
class Holder {
    buf: Buf<i32>
    unsafe fun init() {
        this.buf = bufAlloc::<i32>(arenaOf(this), 1)
    }
    unsafe fun visit(): i32 {
        val b = this.buf
        this.buf = bufGrow(&b, 2)
        return this.buf.cap()
    }
}
unsafe fun via(h: &Holder): i32 { return h.visit() }
fun main(): i32 {
    unsafe {
        val h = Holder(bufEmpty::<i32>())
        h.init()
        val old = h.buf
        val seen = via(&h)
        return old.cap()
    }
}
```

- [ ] **Kontrola.** `field_read_wrapper.bork` zamiast wzrostu tylko zwraca `b.cap()`. Powtórz oba przypadki bez `via`. Wszystkie cztery przechodzą na bazie. Po zmianie oba odczyty po wzroście muszą trafić w T1 na `BufCap` starej kopii **w `main`**, a oba odczyty po funkcji tylko czytającej muszą przechodzić. `field_grow_reload` dodatkowo odróżnia nowe `h.buf` od starego aliasu; `field_lost_reload` sprawdza brak zapisu nowego bufora do pola.
- [ ] `src/mir/lease.rs:1601–1626` czyści `fo` oraz `revived`. `Bufs::invalidate_revived_fields` w `storage.rs:258` nie zmienia `Fact.consumed` ani `dead`. Nie wystarczy powtórzyć czyszczenia. W `Summaries` opisz również wzrost przez pole niezależnie od indeksów bezpośrednich argumentów `Buf`, typu wyniku i `field_preserving`.

#### C2.2. Kontrakt: `Strict` ma pierwszeństwo przed `AllowEmpty`

- [ ] W `H.extend` z `buf.bork` operacja `bufGrow(&b, 2)` w arenie `this` daje wymaganie dla `(1,0)` i skutek `relocates = {1}`. W `H.write` z `empty_mixed.bork` operacja `slotStore(&b, 0, r)` na `Buf<ArenaRef<N>>` dotyczy **tej samej pary**, ale nie pozwala na `Empty` ani nie relokuje bufora. Nie zakładaj właściciela parametru na wejściu. Odczyt `cap()` nie wymaga równości właścicieli.
- [ ] Zastąp zbiór par mapą wymagań. W proponowanym typie kolejność wariantów jest celowa: `max` wybiera ostrzejszy warunek i mniej precyzyjną gwarancję o polach. Brak klucza oznacza brak wymagania tylko w **zweryfikowanym** podsumowaniu. Brak podsumowania nigdy nie oznacza braku skutków.

```rust
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum OwnerReq { AllowEmpty, Strict }

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum FieldGrowth { NoGrowth, Rebound, Unknown }

#[derive(Clone, Debug)]
struct BufEffects {
    requires: BTreeMap<(usize, usize), OwnerReq>, // (indeks bufora, indeks właściciela)
    relocates: BTreeSet<usize>,                  // bezpośrednie argumenty buforowe
    fields: FieldGrowth,                         // skutek także przez obiekt, bez argumentu Buf
}

impl BufEffects {
    fn require(&mut self, pair: (usize, usize), req: OwnerReq) {
        self.requires.entry(pair).and_modify(|r| *r = (*r).max(req)).or_insert(req);
    }
}

#[test]
fn a_strict_requirement_wins_in_either_order() {
    use OwnerReq::{AllowEmpty, Strict};
    for order in [[AllowEmpty, Strict], [Strict, AllowEmpty]] {
        let mut e = BufEffects {
            requires: BTreeMap::new(), relocates: BTreeSet::new(), fields: FieldGrowth::NoGrowth,
        };
        for req in order { e.require((1, 0), req); }
        e.require((2, 0), AllowEmpty);
        assert_eq!(e.requires[&(1, 0)], Strict);
        assert_eq!(e.requires[&(2, 0)], AllowEmpty);
    }
}
```

| Operacja | Wymaganie | Relokacja starego opisu bufora |
|---|---|---|
| `BufGrow`, `SegGrow` | `AllowEmpty`: udowodnione `Empty` **albo** zgodny właściciel | Tak |
| `SlotStore` z docelową areną | `Strict`: udowodniony zgodny właściciel, bez wyjątku `Empty` | Nie |
| `cap()` | Brak | Nie |
| Wzrost lub `SlotStore` na tej samej parze | `Strict` | Możliwa, więc uwzględnij ją w wywołującym |

- [ ] Przy każdym osiągalnym użyciu rozwiąż `Entry(i)` oraz bieżące `Own::Param(j)` areny docelowej. W wrapperze najpierw przemapuj formalne indeksy na argumenty wrappera, **potem** wykonaj `require`. Na złączeniach i przy składaniu podsumowań: wymagania łącz przez `max` na każdym kluczu, `relocates` przez sumę, `fields` przez `max`. Nie używaj `extend` nadpisującego mapę. `SlotStore` na **nowym wyniku** wzrostu nie jest zapisem do starego `Entry(i)`.
- [ ] `Strict` sprawdzaj na każdej alternatywie. `join` w `lease.rs:376–386` redukuje `Own::Empty` z innym właścicielem do tego właściciela. Dlatego samo `st.f` może ukryć ścieżkę pustą. Sprawdź również `Fact.alts` z `storage.rs`: możliwe `Store::Empty(_)` wyklucza `Strict`, a dla `AllowEmpty` każda niepusta alternatywa wymaga zgodności. Przekazane dalej `Entry(i)` niesie wymóg do miejsca, gdzie można go rozstrzygnąć. Nie utożsamiaj `bufEmpty` z dowolnym `cap() == 0` ani z brakiem informacji. Zachowaj kontrolę granic i kontrolę obecności areny w MIR.
- [ ] **Testy z `H.dispatch(b, flag)`.** Jedna gałąź wywołuje `this.expand(b)`, druga `this.write(b)`. W `empty_mixed_reversed` odwrócono kolejność gałęzi. Obie muszą być osiągalne w MIR. Dla obu wersji pobierz z podsumowań efekty `H.dispatch`, `H.expand`, `H.write` odpowiednio jako `dispatch`, `expand`, `write`. Sprawdź:

```rust
assert_eq!(dispatch.requires.get(&(1, 0)), Some(&OwnerReq::Strict));
assert!(dispatch.relocates.contains(&1));
assert_eq!(expand.requires.get(&(1, 0)), Some(&OwnerReq::AllowEmpty));
assert_eq!(write.requires.get(&(1, 0)), Some(&OwnerReq::Strict));
assert!(!write.relocates.contains(&1));
```

- [ ] `empty_grow` (tylko wzrost z `Empty`) i `owned_mixed` (zgodna arena) mają przejść. `empty_mixed`, `empty_mixed_reversed` oraz `joined_mixed` (`Empty` lub alokacja w prawidłowej arenie) muszą zostać odrzucone przy `H.run → H.dispatch`. Wymagaj **jednego** T1 wskazującego `H.dispatch` i `Empty`. Dzisiejsze błędy w `H.expand` i `H.write` nie są właściwym negatywem. Osobno sprawdź `require` w obie strony, dwa razy z tym samym argumentem oraz dla dwóch różnych kluczy.

#### C2.3. Przeniesienie skutków przez wrappery i unieważnienie aliasów

- [ ] **Wariant minimalny: bez pełnej analizy ścieżek pól.** Wyliczaj skutek także dla funkcji przyjmujących tylko `Holder`, `&Holder`, `&rw Holder` lub obiekt zagnieżdżony. Przy `BufGrow`/`SegGrow` patrz na `Fact.alts` źródła, nie tylko składnię operandu: lokal załadowany z pola nadal może być `Known(Field)`. Gdy `relocates(i)` po podstawieniu wskazuje na `holder.buf` lub jego kopię, awansuj efekt do efektu pól. Przepuść go przez każdą warstwę wrapperów, także dla wyników `unit` i `i32`. Nie eksportuj `Local`, `RegionId`, `Site` ani identyfikatorów internowanych w obcym ciele.

| `fields` | Kiedy wolno użyć | Działanie po powrocie |
|---|---|---|
| `NoGrowth` | Udowodniono brak relokacji pól na wszystkich osiągalnych ścieżkach, łącznie z wywołaniami. | Zachowaj stare kopie, o ile nie trafia w nie osobny efekt `relocates`. Nie odtwarzaj wcześniej utraconych dowodów. |
| `Rebound` | Relokacja możliwa, ale na każdej ścieżce z relokacją przed normalnym powrotem dowiedziono ponownego przypisania żywego bufora do dotkniętego pola. | Zużyj stare kopie. Pozwól na **nowy** odczyt poprawnie zapisanego pola, nie ożywiaj starej kopii. |
| `Unknown` | Nie wiadomo, przez które pole doszło do wzrostu lub czy je przywrócono. Także nieprzeanalizowane wywołanie z dostępem do bufora, rekurencja, pośrednie wywołanie z nieznanym środowiskiem. | Zużyj wszystkie możliwe stare aliasy. Nie ufaj także potencjalnie zużytym polom bez nowego dowodu. Brak dokładnego klucza nie uzasadnia pominięcia efektu. |

- [ ] `NoGrowth` nie wynika z pustego `relocates`. `field_preserving == false` nie jest dowodem wzrostu: zwykły zapis i relokacja różnią się. Dla `Rebound` wymagaj tego samego miejsca i rzeczywistego zapisu świeżej pamięci po ostatnim wzroście na **każdym** normalnym wyjściu, a nie dowolnego zapisu pod ten sam indeks. Gdy nie umiesz tego wykazać, wybierz `Unknown`. Zachowaj legalny schemat `Vec.reserveExact` / `SegVec.grow`: nowe odczytanie pola po udowodnionym zapisie to nie stary deskryptor.
- [ ] Rozdziel wyprowadzenie warunków w `Summaries::of` od sprawdzenia ich na **każdej** krawędzi `Call`. Nie filtruj błędów po tekście. Funkcja bez wiarygodnego kontraktu, duplikat nazwy, rekurencja, możliwość niekontrolowanego wejścia przez domknięcie czy weryfikacja pojedynczego ciała nie mogą zyskać założeń o właścicielu. Brak wiedzy o relokacji propaguj dalej jako `Unknown`, jeśli wywołanie może dosięgnąć bufora (`may_hold_buf`, z uwzględnieniem dereferencji i środowiska). Nie używaj `holds_buf` wykluczającego `Vec` z reguły kopiowania.
- [ ] **Kolejność w `Ctx::block`:** (1) sprawdź SP na wejściu w wywołanie i żywotność argumentów, (2) zrób migawkę przed `kill(dest)`, sprawdź wymagania i rozwiąż źródła, (3) zastosuj wszystkie możliwe relokacje, (4) zdefiniuj wynik. Do porównania właścicieli użyj `read`, `cur_owner`/`resolve_cur`; dwa `None`, `Old`, `AnyScoped` czy `!provably_disjoint` nie dowodzą równości. Efekty uwzględnij także przy `dest == argument`, redefinicji przez `*x`, złączeniu i w pętli. Nie przywracaj starej pamięci przez `Forwarded`.
- [ ] **W `storage.rs:193–208,269–294,419–489`:** użyj `Bufs::source_of`/`relocate` dla znanego źródła; dla efektu o nieznanym polu przejdź po lokalnych buforach sprzed wywołania, także bez wpisu w `names`. Jeżeli którakolwiek alternatywa może być dotknięta (`Known(Field)`, `Entry`, `Unrecorded`, połączenia i ich kopie), ustaw `Fact.consumed` przez `mark_consumed`. Pomijaj tylko udowodnioną rozłączność i nowo definiowany wynik. Przy `Unknown` bez precyzyjnego źródła wykorzystaj istniejącą konserwatywną ścieżkę `Unrecorded`/`any_field_dead` z anulowaniem `revived`. Przy `Rebound` nie zatruwaj automatycznie kolejnych odczytów nowego pola. `revive` dotyczy miejsca, **nigdy** wartości `old` zachowanej przez wywołującego. `Fact.consumed` łącz przez OR. Zachowaj istniejące unieważnianie `fo` i `revived` niezależnie od nowego efektu.
- [ ] **GREEN.** Na `buf`, `seg`, `slot_ref_live`, `slot_adap_live`, `read`, `forward` wymagaj czystego weryfikatora i emisji. `cross` — błąd właściciela przy wywołaniu; `after` i `forward_after` — wyłącznie odczyt zużytego aliasu. Dla pola: `field_read_{direct,wrapper}` i `field_grow_reload` czyste, `field_grow_{direct,wrapper}` i `field_lost_reload` odrzucone przy odczycie w `main`. Warianty: dwie warstwy wywołań, wzrost tylko po jednej stronie złączenia, dwie kopie, druga niezależna alokacja, `SegGrow` i nieznane wywołanie. W `tests/executable_gate_emission.rs` powtórz pary przez `assert_emits` i `assert_rejected_and_not_emitted`. Publiczny CLI wciąż ma odrzucać `unsafe` niezależnie od werdyktu MIR. Commit: `fix(mir): check buffer owner requirements and propagate field growth across calls`.

### C3. Zakończyć decyzję o transferze

- [ ] W RFC §5.5 i §17.1 zapisz finalny kontrakt: nieudowodniona lub różna arena → błąd T1 przed emisją LLVM. `BufGrow` w tej samej arenie przenosi uchwyty, zeruje źródło przed następnym punktem kolekcji i nie zmienia liczby dzierżaw. `SegGrow` dodaje segment, nie kopiuje istniejących slotów, ale stary deskryptor nadal jest zużyty w MIR. Indywidualna zmiana właściciela odbywa się przez `Store` / `Rehome` z nabyciem nowej dzierżawy **przed** zwolnieniem starej.
- [ ] Zachowaj `tests/mir_build.rs:465–524`, `tests/adaptive_mutations.rs:130–151,174–207`, `src/codegen/llvm/mod.rs:425–475` jako kontrole. Uzupełnij parę `SegGrow`: obecna, ale błędna arena vs prawidłowa, nie tylko `arena=None`. Potwierdź tę samą regułę dla obu rodzajów uchwytów. Nie dodawaj automatycznego przenoszenia całych buforów między arenami. Commit: `test(mir): pin static rejection of cross-owner raw growth`.

## D. `Clone`: najpierw ustalenie znaczenia, potem weryfikacja  ·  #426.2

### D0. Warunek wejścia — pomiar i decyzja dla każdej ścieżki

**Nie zmieniaj buildera, nie odwracaj oczekiwań testów ani nie aktualizuj goldenów przed zakończeniem D0.** Na `a500260` cztery sondy przechodzą frontend i `--emit-mir`. To potwierdza kształt programu, **nie** wartości liczników. Rewizja 2 nie zawiera pomiarów runtime; D1 pozostaje zablokowane do ich zapisania i uzgodnienia kontraktu.

- [ ] **Zmierz stan wyjściowy.** Z czystego checkoutu `a500260` z LLVM 23 i `clang`, po rozpakowaniu załącznika obok repozytorium, uruchom poniższy skrypt. Powtórz na czystej bazie D po A–C, podając jej pełny SHA. Nie mierz na zmodyfikowanym builderze. Skrypt zapisuje `rc.tsv`, MIR i strumienie procesu w nowym katalogu, a rozbieżność między runtime release i `-g` przerywa pomiar.

```bash
# Na a500260 (skrypt sprawdza dokładny SHA):
bash ../426/measure-d0.sh
# Na bazie D po A–C, w osobnym czystym checkoutcie:
bash ../426/measure-d0.sh "$(git rev-parse HEAD)"
```

- [ ] **Zapisz osiem pomiarów na rewizję:** cztery programy × dwa runtime, kolektor wyłączony. Dla każdego zapisz `(S0,W0)` tuż przed wiązaniem, `(S1,W1)` przy żywej kopii i `(S2,W2)` bezpośrednio po jej sprzątnięciu. `S = strongCount`, `W = weakCount`. Sprawdź obecność tej samej wartości, sześć liczb na stdout, exit 0 oraz pełny raport audytu dla `-g` przez `parse_audit_report`, w tym osobno `outstanding == 0`. `S2−S0` i `W2−W0` mają wynosić zero. Inny wynik lub zmiana między bazami wymaga wyjaśnienia przed D1.

| Sonda w `public/` | Jak powstaje źródło w MIR bazy | Co rozstrzygnąć osobno |
|---|---|---|
| `clone_val_strong` | Starszy `a` → `Clone → Temp → move` do `b` w młodszym bloku | Czy lokalna kopia zachowuje Strong, czy jest przejęciem w młodszej arenie? |
| `clone_val_weak` | Młodszy `a` ustawiony przez `Store`; zewnętrzny `keep` utrzymuje cel | Czy wiązanie zachowuje Weak, bez dodatkowej dzierżawy Strong? |
| `clone_when_strong` | Payload `Slot.Held` w starszej arenie, bezpośredni `Clone` do `Val` w ramieniu | Czy ramię tylko sprząta kopię, czy staje się nowym właścicielem? |
| `clone_when_weak` | `Slot.Held` utworzony w młodszym bloku, cel żyje dzięki `keep` | Jak zachowuje się ten sam odczyt słabej krawędzi w ramieniu? |

- [ ] **Oddziel obserwację od decyzji.** `(+1,0)` w trakcie oznacza dodatkowy silny uchwyt, `(0,+1)` — słaby. To interpretacja delt, nie zmierzone wyniki. Zmiana Strong→Weak odróżniłaby oba warianty; Weak→Weak sama nie dowodzi tożsamości właściciela. Porównaj też MIR (`Clone`, `Store`, `Rehome`, `RegisterDrop`), relację wieku aren i RFC §5.1/§5.5. `src/codegen/llvm/ref_ops.rs:102–128` usuwa tymczasową kopię przed odczytem licznika; nie dodawaj obserwacji `if val` w oknie pomiarowym.
- [ ] **Zatwierdź tabelę decyzji** w `docs/superpowers/plans/2026-12-16-426-evidence.md`: `ścieżka | SHA | S/W przed, w trakcie, po | właściciel klasyfikacji | kto sprząta | chroniona kopia albo przejęcie | wymagany protokół | dopuszczalna zmiana wyniku`. Wypełnij cztery wiersze powyżej i osobno sklasyfikuj odczyt tymczasowy, pole/element, przekazanie przez ABI i trwały zapis. Samo `r0 != r1`, `LocalKind::Val`, `RegisterDrop(Current)` lub zerowy bilans po wyjściu **nie wystarczają**. Różnice semantyki względem bazy wymagają jawnej decyzji właściciela. Commit D0: `test(mir): record clone classification before changing lowering`.

### D1. Testy wynikające z decyzji D0

**Pliki:** `src/mir/tests.rs:829–872,955–1009,1446–1479`, `tests/adaptive_mutations.rs:148–173`, `tests/mir_build.rs`, `tests/executable_gate_emission.rs`.

- [ ] **Dopiero teraz** zdefiniuj negatyw T1. Dla **chronionej kopii** klasyfikacja i właściciel logiczny źródła pozostają, a młodsza arena może odpowiadać wyłącznie za zwolnienie. Pozytyw: odczyt w dozwolonym zakresie, jeden cleanup. Negatyw: utrata ochrony albo przekazanie kopii do slotu, dla którego D0 wymaga nowego właściciela, bez właściwego transferu. Nie odrzucaj prawidłowej kopii na podstawie innej areny zwolnienia.
- [ ] Dla **przejęcia** wymagaj udowodnionego wspólnego właściciela albo jawnego `Store`/`Rehome`. Z produkcyjnego poprawnego MIR usuń tylko transfer i pozostaw poprawny przepływ operandów oraz zwolnienie. T1 ma wskazać nieuprawnione przejęcie, a nie błąd struktury, typu lub `RegisterDrop`. Jeżeli oba badane wiązania okażą się chronionymi kopiami, wybierz jako negatyw rzeczywisty zapis do slotu innego właściciela.
- [ ] Wzoruj się na `sp_safepoint_between_clone_and_register_drop_is_rejected`. `direct_clone` i `nested_clone` oraz ich wersje skrócone z `t = Clone(a); b = move t` do `b = Clone(a)` są **kontrolami równoważności**, a nie z góry założonym rozróżnieniem OK/T1. Sprawdź tożsamość źródła, miejsca docelowego i tymczasowego oraz ten sam cleanup. Testuj też złączenie, w którym tylko jedna ścieżka zmienia właściciela, i alias starszej instancji areny.

### D2. Minimalna zmiana wynikająca z kontraktu

**Pliki:** `src/mir/lease.rs:237–258,376–447,1447–1468,2225–2249,2312–2356,2477–2492,2858–2882,2916–2957`. Przejrzyj miejsca emisji w `src/mir/build/refs.rs:91–95,143–147`, `place.rs:95–103`, `expr.rs:351–365`, `own.rs:228–264,491–535`, `stmt.rs:50–82`.

- [ ] `carrier` to zbiór możliwych źródeł klasyfikacji, `outlives_holder` sprawdza czas życia, a `registered` dotyczy zwolnienia. `crates/bork_runtime/src/refs.rs:131–144` zachowuje rodzaj uchwytu bez ponownej klasyfikacji. Nie zamieniaj żadnej z tych informacji w dowód równości. Gdy istniejące fakty nie wystarczą, użyj w `S` faktu `ref_owner: BTreeMap<Local, Own>` ze złączeniem `agree` i usuwaniem w `kill_with`.
- [ ] `Create` bierze źródło klasyfikacji z `source`, `Store` i `Rehome` z `owner`. Klon i przeniesienie przez tymczasowe miejsce zachowują pochodzenie do właściwego przejęcia. Na złączeniu zachowaj obowiązek także z jednej gałęzi. Wyklucz dowody oparte o `Foreign`, `AnyScoped`, poprzednią instancję i nieśledzoną projekcję. Nie gub `Conf`, `pending`, ochrony tymczasowej ani kontroli pojedynczego zwolnienia.
- [ ] Zmieniaj builder **tylko** dla przejęcia stwierdzonego w D0, którego nie realizuje poprawnie. Dla nowego slotu innego właściciela użyj `Clone → Temp → materialize` (`Rehome` do właściwej areny) → przypisanie → jedna rejestracja; dla nadpisania `Store`. Nie wprowadzaj `Rehome` przed zwykłym `IsNone`/`Observe` ani ponownie w ścieżkach #464. Jeśli kontrakt nie wymaga zmiany buildera, zostaw go w spokoju.
- [ ] W goldenach bazy 731 klonów trafia do `Temp`, a 32 w 18 programach bezpośrednio do `Val` z wariantów enuma. `match_expr` deklaruje wiązanie przed wejściem w ramię, a rejestruje zwolnienie w ramieniu. Nie zmieniaj z góry oczekiwań `clone_into_var` i `clone_registered`; zachowaj niezależne kontrole czasu życia, pełnego `TyId`, `Conf: Clone`, podwójnego zwolnienia i okna T1.
- [ ] **GREEN.** Powtórz pomiary D0 po zmianie i porównaj z decyzjami per wiersz. Dopiero po zgodności oceniaj różnice goldenów. Sprawdź `programs/build/enums/match_ref_counts.bork`, `arena_refs/ref_field_assigned_from_inner_scope.bork`, `move_and_promote/ref_array_out_of_block.bork`, `tests/mir_build.rs::elvis_on_weak_field_observes_the_field_clone_without_rehome`, `tests/safe_ref_managed_field.rs` i `tests/adaptive_mutations.rs`. Commit: `fix(mir): verify clone ownership at actual transfer sites`.

## 5. Dowody dla każdego kryterium  ·  #426.5

### 5.1. Klasyfikacja i liczniki po wzroście (razem z C)

- [ ] Wykorzystaj `programs/build/{vec,segvec}/ref_counts_across_arenas.bork` (dziesięć wstawień, `promote`, `clear`) i `programs/build/adaptive_refs/{buf,vec,segvec}_holds_ref_cycle.bork`. Nie dubluj ich. Nowy test w `tests/adaptive_refs.rs::cli` ma izolować **samą granicę wzrostu**. Włóż jeden uchwyt i trzy `None`, sprawdź liczniki, dodaj piąte `None`, sprawdź ponownie. To wymusza wzrost, ale piąty element nie dodaje dzierżawy.
- [ ] Użyj jednego wzorca (`public/counts.bork`) z trzema parametrami: kontener, rodzaj uchwytu, miejsce utworzenia kontenera. Nie zakładaj, że `SegVec` podwaja pojemność jak `Vec`: przy piątym elemencie `SegVec` dołącza drugi segment bez kopiowania slotów. W MIR potwierdź obecność `BufGrow` lub `SegGrow` we właściwej instancji oraz rzeczywistą relację aren. Warianty i wartości liczone względem stanu początkowego `s`, `w`:

| Właściciel / typ | Klasa | Po 4. i po 5. `push` | Po `clear` i na końcu |
|---|---|---|---|
| Starszy kontener, `ArenaRef` | Strong | `(s+1,w)` | `(s,w)` |
| Młodszy kontener, `ArenaRef` | Weak | `(s,w+1)` | `(s,w)` |
| Młodszy kontener, `Ref` | Back | `(s+1,w)` | `(s,w)` |

- [ ] `v.get(0)` ma rozpoznać pierwotny cel. W debugowym bliźniaku **bez `get`** potwierdź klasę `Back` przez `adaptive_backward_leases > 0`, a nie jedynie przez `strongCount` lub `backward_seen`: odczyt z `Rehome` mógłby sam wytworzyć krawędź. Sprawdź też `hidden_backward_leases == 0` i `outstanding == 0` w tych acyklicznych próbach. Użyj `parse_audit_report`, nie wyszukuj dowolnego zera w stderr.
- [ ] W `tests/adaptive_refs.rs:168–216,266–328` użyj `scratch`, `bork`, `run`, `verify` oraz `row`. Każdy z sześciu wariantów uruchom w release i `-g`, z GC Off (obie zmienne wyłączone), Pending (`BORK_ADAPTIVE_GC=tracing`) i Eager (dodatkowo `BORK_ADAPTIVE_GC_EAGER=1`). Dla `-g` włącz `BORK_LEASE_AUDIT=1`. Razem **36 wyników**, osobno od dotychczasowych 198. Kontrole bez `get` zapisz oddzielnie. Nie zmieniaj `ROWS`, `tests/legacy_build_corpus.txt` ani liczników w `tests/programs.rs:116–134`, jeśli test generujesz w katalogu tymczasowym. Oczekiwane: kod 0, pusty stdout, kompletny raport dla `-g`, zero naruszeń. Samo ustawienie `tracing` nie jest dowodem wykonania kolekcji.

### 5.2. Minimalny zestaw mutacji

Punkt wyjścia: czysty przypadek przechodzi. Zmień **jedną** regułę w izolowanej kopii, potwierdź kompilację i upadek wskazanej asercji, cofnij tę zmianę, powtórz kontrolę. Błąd kompilacji testu, nieosiągalne ciało, odrzucenie `unsafe` w CLI i awaria środowiska nie liczą się jako wykrycie mutacji.

| Mutacja | Co ma ją wykryć |
|---|---|
| A1: zawsze odrzuć ponowną alokację; A2: zachowaj stary wpis po odtworzeniu celu | `loop_root` / `an_age_proof_does_not_survive_the_arena_instance_it_was_made_for` |
| B-M1: zawsze `unknown`; B-M2: pomiń nieznany zwrot albo podstaw zły indeks | `relay`, `relay_arg_or_none` / mieszany zwrot i permutacja argumentów |
| B-M3: `FreshFree` wymazuje brak dowodu SP albo tworzy `Root::By` | `fresh_sp` z wcześniejszym zwolnieniem musi stracić ochronę przy dodanym punkcie kolekcji; sprawdź, że podsumowanie jest aktywne |
| C-M1: `Forwarded` traktuj jak świeży; C-M2: nie przenoś skutku `grow` do wywołującego | `forward_after` / `after`, w obu przypadkach dokładnie odczyt starego aliasu |
| C-M3: załóż `this` bez sprawdzenia wywołania; C-M4: różne `Entry(i)` uznaj za rozłączne | `cross`, dwa miejsca wywołania / jedna pamięć w dwóch argumentach |
| C-M5: pamiętaj tylko wzrost bezpośredniego argumentu; C-M6: zgub skutek w wrapperze | `field_grow_direct` / `field_grow_wrapper` — stary `old` ma być odrzucony |
| C-M7: unieważniaj aliasy po każdym odczycie; C-M8: utożsamij świeży zapis z przywróceniem starej kopii | `field_read_direct`, `field_read_wrapper` / `field_grow_reload` i `field_grow_wrapper` |
| C-M9: przyjmij ostatnie wymaganie zamiast ostrzejszego; C-M10: ignoruj `Empty` w `Fact.alts` | Obie kolejności `empty_mixed` / `joined_mixed`; kontrola `empty_grow` nie pozwala bezwarunkowo zabronić `Empty` |
| C-M11: uznaj pola za odtworzone mimo braku zapisu | `field_lost_reload` — bez dowodu przywrócenia odczyt musi zostać odrzucony |
| D-M1: tylko po D0 usuń transfer w ścieżce przejęcia; D-M2: dodaj `Rehome` do chronionej kopii | Negatyw T1 dla przejęcia / ustalona w D0 klasa i delty liczników dla chronionej kopii, nie sama różnica regionów |
| E1: pomiń zerowanie starych slotów; E2: pomyl klasę zwykłą i adaptacyjną | test IR `ref_buf_grow_zeroes_the_source_right_after_the_bitwise_copy` / porównanie Weak i Back bez `get`. Nie wykonuj wadliwego IR. |

### 5.3. Przebieg i raport

- [ ] Krótkie cykle RED/GREEN: `--lib mir::tests`, `--lib mir::lease`, `--test executable_gate`, `--test mir_build`, a z LLVM także `--test executable_gate_emission` i `--test adaptive_mutations`. Dla każdego nowego pozytywu potwierdź pełną bramkę i produkcyjną emisję. Dla negatywu potwierdź blokadę przed emisją. Programy publiczne dodatkowo zbuduj i uruchom.
- [ ] Przed każdym pushem uruchom pełne `--lib` i wszystkie osiem goldenów. Na tym samym czystym SHA sprawdź workspace i macierz. Wymagane: `clang`, LLVM 23, dostępne biblioteki współdzielone (`LLVM_SYS_231_PREFIX` i `LD_LIBRARY_PATH` wg instalacji oraz `AGENTS.md`). Uruchamiaj po jednym procesie Cargo, w tle, z niskim priorytetem i logiem. Poniżej Bash dla pełnej walidacji, nie wynik z tej sesji:

```bash
set -eu
unset BORK_BLESS BORK_ADAPTIVE_GC BORK_ADAPTIVE_GC_EAGER BORK_LEASE_AUDIT
unset BORK_ADAPTIVE_MATRIX_REPORT BORK_ADAPTIVE_MATRIX_SHA
sha=$(git rev-parse HEAD)
test -z "$(git status --porcelain)"
logs=$(mktemp -d "${TMPDIR:-/tmp}/bork-426.XXXXXX")
printf 'SHA %s\nLogi %s\n' "$sha" "$logs"
check() {
    local label=$1 rc=0
    shift
    nice -n 19 cargo test --locked -j1 "$@" -- --test-threads=1 >"$logs/$label.log" 2>&1 &
    wait "$!" || rc=$?
    printf '%s\t%s\t%s\n' "$sha" "$label" "$rc" >>"$logs/status.tsv"
    if [ "$rc" -ne 0 ]; then tail -n 40 "$logs/$label.log"; return "$rc"; fi
    grep '^test result:' "$logs/$label.log"
}
check lib --lib --features codegen
check goldens --features codegen --test arena_report_golden --test hir_adaptive_refs_golden \
    --test hir_types_golden --test hover_golden --test memory_plan_golden --test mir_golden \
    --test mir_layout_golden --test mono_instances_golden
check gate --features codegen --test executable_gate --test executable_gate_emission \
    --test mir_build --test safepoint_gate --test generated_safepoint --test result_origin \
    --test safe_ref_managed_field --test adaptive_mutations --test adaptive_publication \
    --test adaptive_analyses --test adaptive_shapes --test adaptive_timing
check plain --workspace
check ledger -p bork_runtime --features debug-runtime
check native --workspace --features codegen
export BORK_ADAPTIVE_MATRIX_SHA="$sha" BORK_ADAPTIVE_MATRIX_REPORT="$logs/matrix.md"
check matrix --features codegen --test adaptive_refs cli::adaptive_fixtures_match_their_rows_in_every_configuration
test -s "$BORK_ADAPTIVE_MATRIX_REPORT"
grep -F "$sha" "$BORK_ADAPTIVE_MATRIX_REPORT"
test "$(git rev-parse HEAD)" = "$sha"
test -z "$(git status --porcelain)"
```

- [ ] Odczytaj liczby z logów; zero wybranych testów nie jest sukcesem. Sprawdź oba przebiegi `tests/programs.rs` (428 programów legacy, release i debug), 33 × 2 × 3 = 198 różnych konfiguracji istniejącej macierzy oraz dodatkowe przypadki graniczne. Nigdy nie akceptuj zmiany goldena automatycznie.
- [ ] Uzupełnij `docs/rfcs/0008-adaptive-references.md` §17.A5 oraz §17.1: stan po #434/#440/#460, podsumowania i ich granice, `Clone`, bieżące instancje, statyczne odrzucenie. Skoryguj stare stwierdzenia „brak safepointów”, „brak propagacji przez wywołania”, „wszystkie pętle tracą kolejność” i opis `may_buf`. Zsynchronizuj nagłówek `src/mir/lease.rs:1–17`. Nie zmieniaj historii audytów wcześniejszych wersji bez oznaczenia daty.
- [ ] Załóż `docs/superpowers/plans/2026-12-16-426-evidence.md` na wzór `2026-12-14-440-evidence.md`. Oddzielnie dla B1/B2, C1/C2/C3, D0/D1/D2, A i testów RC zapisz: **SHA → wejście → wynik na bazie → wynik po zmianie → kontrola negatywna → mutacja → warstwa dowodu → komenda i exit code → link do logu CI**. Rozróżniaj test źródłowy, ręcznie zmieniony MIR, emisję LLVM i wykonanie. Nie przepisuj starych wyników jako nowych. Commit: `docs: record lease verifier guarantees and evidence for #426`.
- [ ] Po zgodzie właściciela zamieść pod #426 tabelę per kryterium, wyniki ostatniego pełnego przebiegu i linki do zaakceptowanych zmian. Nie zamykaj zgłoszenia na podstawie samego zielonego CI ani poprzednich PR-ów. Dla review, pushy i rozliczania wątków obowiązuje `AGENTS.md`.

**Definicja ukończenia:** wszystkie publiczne warianty pętli i zwrotu uchwytu przechodzą bez zmiany źródła; dowiedzione wywołania buforowe przechodzą, a brak właściciela, zużyty alias i nieuprawniona zmiana właściciela nie przechodzą; poprzednia instancja areny nie daje nowej ochrony; RC i klasy uchwytów zgadzają się po wzroście; pozostałe wyniki korpusu są niezmienione lub każda zamierzona różnica ma zatwierdzone uzasadnienie. Bez pomiarów i decyzji D0 oraz dowodów na końcowym SHA #426 pozostaje otwarte.
