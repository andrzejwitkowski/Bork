# RFC 0008: Adaptive references (`Ref<T>`) i kolekcja cykli na poziomie aren

- **Status:** Accepted (2026-12-02, #380). Audyty A4, A6, A7, A8 są bramkami weryfikowanymi w issues implementacyjnych (§17).
- **Date:** 2026-12-01
- **Issues:** #106–#125 (mapowanie w §14; treść issues wymaga weryfikacji)
- **Builds on:** [RFC 0002](0002-ownership-typeck-contract.md) (ownership), [RFC 0003](0003-borrows-regions-generics.md) (regions, borrows), [RFC 0006](0006-mir.md) (MIR), [docs/references.md](../references.md) (`ArenaRef<T>`), [docs/arena-allocation.md](../arena-allocation.md).
- **Number:** 0005 jest zarezerwowany przez RFC 0004 (returned borrows).
- **Implementation gate:** kroki M3+ czekają na Type System Project #8. Kroki M0–M2 i M8 są od niego niezależne (§12).

Konwencje:

- **MUSI**, **NIE MOŻE** i **POWINIEN** oznaczają wymagania normatywne.
- Bloki oznaczone **[AUDYT]** wymagają potwierdzenia na kodzie lub testach przed zmianą statusu na *Accepted*.
- Sekcje 3–4 są **normatywną semantyką języka**. Sekcje 5–11 opisują **model formalny i implementację**. Implementacja może się zmieniać, o ile zachowuje §3–§5.

---

## 1. Motywacja

`ArenaRef<T>` w Borku jest zarządzanym uchwytem do obiektu `class`. Runtime klasyfikuje każdy uchwyt na podstawie relacji między areną źródła i areną celu. Krawędź do młodszej areny jest `Strong`, a krawędź do starszej jest `Weak`. Krawędzie `Strong` między różnymi arenami prowadzą zawsze od mniejszego `arena_id` do większego, więc arena-level reference counting nigdy nie spotyka cyklu i nie potrzebuje kolektora.

Ceną jest to, że **młodszy obiekt nie może utrzymać przy życiu starszego**:

```bork
class Node {
    id: i32
    parent: ArenaRef<Node>   // child → parent: Weak (child jest młodszy)
    child: ArenaRef<Node>    // parent → child: Strong
}

fun main(): i32 {
    var saved: ArenaRef<Node> = None
    {
        val parent = Node(1, None, None)
        val child = Node(2, parent, None)
        parent.child = child
        saved = child               // child przeżywa blok
    }
    // parent stracił jedyny strong root; child.parent wygasł
    if val c = saved {
        if val p = c.parent { return p.id }   // nie wykona się
    }
    return 0
}
```

`Ref<T>` pozwala wyrazić relację „dopóki holder jest osiągalny, cel też jest osiągalny”, także wtedy, gdy holder jest młodszy od celu:

```bork
class Node {
    id: i32
    parent: Ref<Node>   // child → parent: liczone także wstecz
    child: ArenaRef<Node>
}
// ten sam main(): zwraca 1 — parent żyje, bo jest osiągalny przez saved → child → parent
```

Tak powstają cykle (`parent → child → parent`). Gdy cały taki cykl przestaje być osiągalny, musi zostać odzyskany, a RC sam tego nie zrobi. RFC definiuje:

1. semantykę `Ref`;
2. model liczonych zależności, który rozszerza istniejące arena-level RC;
3. dwie wymienne polityki kolekcji cykli działające na poziomie aren, wybierane przy starcie programu;
4. warunki safety, completeness i progress;
5. zmiany w runtime, MIR i plannerze oraz plan wdrożenia.

### 1.1 Cele

- G1. Bork pozostaje językiem opartym na arenach. Nie ma globalnego GC obejmującego wszystkie obiekty.
- G2. `Ref` jest opcjonalny. Program bez `Ref` nie wymaga cycle collection (§7.2).
- G3. Stabilne adresy obiektów. Obiekt nigdy nie zmienia adresu fizycznego.
- G4. Wymienne polityki kolekcji cykli wybierane przy starcie (`BORK_ADAPTIVE_GC`), to samo binarium.
- G5. Brak przedwczesnego zniszczenia osiągalnego obiektu w każdej polityce.
- G6. Ograniczenie fragmentacji małych aren dynamicznych.
- G7. Izolowane domeny pamięci per wątek.

### 1.2 Nie-cele (MVP)

- Fizyczna relokacja, kompakcja, ewakuacja.
- Współbieżny lub inkrementalny kolektor.
- Współdzielenie `ArenaRef`/`Ref` między wątkami.
- Statyczna analiza cykli (SCC typów lub allocation groups).
- User-defined destruktory i zasoby wymagające deterministycznego `close`.

---

## 2. Stan istniejący (punkt odniesienia)

Wszystkie odwołania dotyczą `main` @ `a3a2d39`.

| Element | Miejsce | Fakt istotny dla RFC |
|---|---|---|
| `RefHandle { control, object, kind }` | `crates/bork_runtime/src/refs.rs` | `control` to token `ArenaId` (nie wskaźnik), `object` to stabilny adres |
| `RefKind { None, Arena, Borrow, Strong, Weak }` | `arena.rs` | `repr(u8)` |
| `classify_internal` | `arena.rs` | `src == tgt` → Arena; cel jest przodkiem → Borrow; `src.id < tgt.id` → Strong; w pozostałych przypadkach Weak |
| `ArenaControl` | `arena.rs` | `strong_count`, `weak_count`, `live_scoped_children`, `state`, `mode`, `payload`, `drops` |
| `ArenaMode` | `arena.rs` | `DomainRoot`, `Lexical`, `DynamicFree` (rodzic R0), `DynamicScoped` (rodzic leksykalny) |
| `destroy_control` | `arena.rs` | `Alive → Destroying → Dead`. Dropy LIFO. Asercja `scoped dynamic child outlived its parent`. **Kaskada rekurencyjna** |
| `Arena::new` | `arena.rs` | alokuje od razu stronę 4 KiB |
| `RuntimeState` | `arena.rs` | `thread_local` + `RefCell` + `HashMap<ArenaId, ArenaControl>`. Id monotoniczne, bez reuse |
| Placement | planner (`memory.rs`), plan 2026-10-06 | construction group: obiekt + owned pola. Arena wybierana **przed alokacją**. Brak retroaktywnej relokacji. `LexicalScope` (scoped) tylko z confinement proof. Argumenty wywołań i zwracane `ArenaRef` → `Program` |
| `construct_arena` | `src/mir/build/own.rs` | `ArenaCreateDynamic` i zaraz po nim `RegisterStrongRoot { owner, arena: fresh }` |
| `root_object_arena` | `src/codegen/llvm/value_ops.rs` | `bork_arena_root_strong_if_dynamic(owner, object_arena)` przy kopiowaniu wartości trzymającej obiekt (closure env, nullable, enum). **Bez kontroli porządku id** |
| `RefOp::MoveOut` | `src/mir/build/refs.rs` | zawsze `dst: Place::local(..)` |
| Observation | `refs.rs` | `observe` pinuje Strong/Weak przez `retain_strong`. `release_observation` bierze `RefObservation` **przez wartość** i nie zeruje slotu, więc `ObservationRelease` po którym następuje drop zarejestrowanego slotu zwalnia ten sam guard dwa razy (underflow `strong_count`) |
| `bork_ref_equal` | `refs.rs` | najpierw `ref_is_none` (wygasłe Weak są równe), potem `(control, object)` |

---

## 3. Semantyka języka (normatywna)

### 3.1 Typ `Ref<T>`

- `Ref<T>` podlega tym samym ograniczeniom co `ArenaRef<T>`: `T` to nie-nullowalna `class`, a `Ref<Ref<T>>` i `Ref<ArenaRef<T>>` nie są wspierane.
- Dostęp wymaga obserwacji (`if val`, `when`, `?.`), tak jak w `ArenaRef<T>`.
- `Ref<T>` może wystąpić wszędzie tam, gdzie `ArenaRef<T>`: lokal, pole, element tablicy/`Vec`/`Buf`, payload enumu, capture closure, parametr generyczny po monomorfizacji.

### 3.2 Osiągalność

**Definicja (Live).** Obiekt jest **osiągalny**, jeśli istnieje ścieżka od rootu programu do jego areny po krawędziach liczonych (§5.2). Rooty to: domena (R0), aktywne areny leksykalne, wartości trzymane przez aktywne ramki wykonania i aktywne obserwacje.

- Krawędź `ArenaRef<T>` od areny młodszej do starszej **nie** utrzymuje celu (Weak).
- Krawędź `Ref<T>` **zawsze** utrzymuje cel, dopóki holder jest osiągalny.
- Osiągalność jest pojęciem grafowym. „Niezależny holder” to holder osiągalny od rootu ścieżką, która nie prowadzi przez sam cel. Jest to równoważne zwykłej osiągalności: najkrótsza ścieżka od rootu do celu nie przechodzi przez cel.

**Jednostka życia.** Obiekt żyje dokładnie tak długo jak jego **arena logiczna** (§4.1). Jeśli arena zawiera kilka obiektów (construction group), osiągalność jednego utrzymuje wszystkie (*arena-granular lifetime*). To istniejąca semantyka `ArenaRef<T>`.

### 3.3 Konwersje

| Konwersja | Semantyka |
|---|---|
| `ArenaRef<T> → Ref<T>` | dozwolona niejawnie przy przypisaniu do slotu `Ref`. Jeśli źródło jest wygasłym Weak, wynikiem jest `None`. Może **przedłużyć** życie celu |
| `Ref<T> → ArenaRef<T>` | dozwolona. Wynik klasyfikowany jak zwykły `ArenaRef` (może być Weak). Może **skrócić** życie celu |
| kopia, `move`, zapis pola, push do kontenera | jak dla `ArenaRef<T>`. Klasyfikacja względem nowego właściciela slotu |

**Właściwość I12.** Niepusty `Ref<T>` nigdy nie wygasa: obserwacja niepustego `Ref` zawsze się udaje. `None` w `Ref` powstaje wyłącznie przez przypisanie `None`, `move` albo konwersję z wygasłego `ArenaRef`.

### 3.4 Przykłady

```bork
class Node {
    id: i32
    parent: Ref<Node>
    child: ArenaRef<Node>
}

// (a) Niezależny holder utrzymuje cel
fun a(): i32 {
    var keep: ArenaRef<Node> = None
    {
        val p = Node(1, None, None)
        val c = Node(2, p, None)   // c.parent: Ref do starszego p (liczone)
        p.child = c
        keep = c
    }
    if val c = keep {
        if val p = c.parent { return p.id }   // 1
    }
    return 0
}

// (b) Cykl bez rootu jest odzyskiwany
fun b() {
    val p = Node(1, None, None)
    val c = Node(2, p, None)
    p.child = c
}
// po wyjściu: p ⇄ c tworzą cykl bez rootu → zostanie odzyskany (§3.5)

// (c) Zwykły ArenaRef nie aktywuje adopcji
class Plain {
    id: i32
    parent: ArenaRef<Plain>
}

fun c(): i32 {
    var keep: ArenaRef<Plain> = None
    {
        val p = Plain(1, None)
        val q = Plain(2, p)        // q.parent: Weak
        keep = q
    }
    if val q = keep {
        if val p = q.parent { return p.id }
    }
    return 0   // 0 — jak dziś
}

// (d) Konwersje
fun d(r: ArenaRef<Node>): ArenaRef<Node> {
    val strong: Ref<Node> = r      // ArenaRef → Ref: liczony lease
    val back: ArenaRef<Node> = strong       // Ref → ArenaRef: zwykła klasyfikacja
    return back
}
```

### 3.5 Kontrakt obserwacji (relaxed)

**[DECYZJA WŁAŚCICIELA D1]**

1. Każdy osiągalny obiekt pozostaje dostępny. Żadna polityka nie może zniszczyć osiągalnego obiektu.
2. Nieosiągalny obiekt **może** pozostać fizycznie żywy do momentu jego kolekcji.
3. Obserwacja Weak (`if val` na `ArenaRef` w kierunku wstecznym) nieodzyskanego obiektu **może** się udać. Udana obserwacja tworzy liczony lease, więc obiekt znów staje się osiągalny.
4. Po rozpoczęciu niszczenia areny obserwacja i upgrade są niemożliwe.
5. Od momentu kolekcji, a więc od polityki, zależą: wynik Weak upgrade, `IsNone`, `Eq` (wygasłe Weak są równe sobie), `strongCount` i `weakCount`.
6. Dopóki w domenie nie powstał żaden backward lease (§7.2), kolektor nie działa, a powyższe operacje zachowują się dokładnie jak w Borku sprzed tego RFC.
7. `strongCount` i `weakCount` są **diagnostyką runtime**, a nie stabilnym kontraktem między politykami. **[DECYZJA D6]**

### 3.6 Collection points

- MVP: brak publicznego builtin `collect()`. **[DECYZJA D2]** Runtime test harness udostępnia `force_collect()`: pełną kolekcję (§9.3) wykonywaną wyłącznie w stanie spełniającym SP (§8.4).
- Po `force_collect()` zbiór żywych aren jest **kanoniczny względem bieżącego grafu i rootów** (= zbiór osiągalnych). Nie oznacza to identycznego stanu dwóch wykonań, które wcześniej różniły się wynikiem obserwacji (§3.5 pkt 5).

---

## 4. Pamięć logiczna i fizyczna

### 4.1 Arena logiczna

Arena logiczna to jednostka własności i życia:

- `ArenaControl` (id, rodzic, stan, liczniki);
- rozliczanie lease'ów;
- drop registry;
- stan kolekcji.

Każdy obiekt należy do dokładnie jednej areny logicznej przez całe życie. **Fizyczny adres obiektu nigdy się nie zmienia.**

### 4.2 Payload i allocator fizyczny

```text
Logical arena        ArenaControl · lease accounting · drop registry · collection state
     │
Payload storage      Small { bloki size-class } | Paged (dzisiejsza Arena) ; duże bloki osobno
     │
Physical allocator   size classes · spans · allocation bitmaps · page pool
```

- **Small:** arena posiada listę (inline, mała pojemność) bloków z globalnych size classes. Alokacja to nowy blok. `free`/`grow` zwracają blok do size class. Zniszczenie areny zwalnia jej bloki.
- **Paged:** dzisiejsza `Arena` (strony 4 KiB, bump, free listy). Przejście Small → Paged następuje po przekroczeniu progu bajtów lub liczby bloków. Istniejące bloki zostają na miejscu.
- **Large:** bloki powyżej progu size classes, z osobnej ścieżki.
- Areny leksykalne pozostają Paged.

Rozmiary `ArenaControl`, `SmallPayload`, `BlockRef` i `DropEntry` to **cele projektowe** (hot control ~64 B), weryfikowane przez `size_of` w testach z uwzględnieniem paddingu i metadanych spanów. **[AUDYT A6]**

### 4.3 Konsekwencja: floating garbage

Arena jest najmniejszą jednostką odzyskiwania. `Ref` do małego obiektu w dużej construction group utrzymuje całą grupę. Size classes rozwiązują problem małych aren zajmujących pełną stronę, ale **nie** retencję dużych grup. Środki zaradcze w kolejności: (1) granice construction groups w plannerze, (2) dopiero potem ewentualna relokacja w osobnym RFC.

---

## 5. Model formalny

### 5.1 Węzły i właściciele lease'ów

```text
R0                 domena (root, żyje przez cały proces)
L                  areny leksykalne (Alive ⇒ root; bez licznika)
D = D_free ∪ D_sc  areny dynamiczne (licznik rc); D_sc = DynamicScoped
```

Każdy **counted lease** ma logicznego właściciela:

```text
LeaseOwner =
    ExternalRoot                 // R0, globalne rooty domeny
  | LexicalOwner(l)              // lease zarejestrowany w arenie leksykalnej l (np. ukryty root)
  | ScopedTemporary(scope)       // wartość tymczasowa ramki/regionu; żyje nie dłużej niż scope
  | ScopedObservation(scope)     // observation guard; żyje nie dłużej niż scope
  | DynamicOwner(d)              // lease przechowywany w payloadzie lub drop registry areny d ∈ D
```

Fizyczne miejsce przechowania (rejestr, lokal LLVM, slot) **nie** wyznacza właściciela. Właściciela wyznacza protokół (§5.5).

**L0.** `owner ≠ target` dla każdego lease z `DynamicOwner`. Self-reference wewnątrz areny jest niepoliczonym `RefKind::Arena`. Runtime MUSI asertować L0 w każdym punkcie atrybucji (§5.5), również w `register_strong_root`.

### 5.2 Krawędzie i `RefKind`

Klasyfikacja uchwytu (`adaptive` wynika ze statycznego typu slotu docelowego):

```text
classify(owner_arena, target, adaptive):
    if owner_arena == target                 → Arena    (nie liczony)
    if target ścisłym przodkiem owner_arena  → Borrow   (nie liczony)
    if id(owner_arena) < id(target)          → Strong   (liczony, Ordered; bez zmian względem dzisiejszego classify_internal)
    if adaptive                              → Back     (liczony, Backward; jedyna zmiana: gałąź id(owner) > id(target))
    else                                     → Weak     (nie liczony; weak_count metadanych)
```

| `RefKind` | Liczony | Klasa lease | Uwagi |
|---|---|---|---|
| `None` | — | — | pusty |
| `Arena` | nie | — | życie wynika z życia tej samej areny |
| `Borrow` | nie | — | cel jest przodkiem (R0 lub leksykalny) |
| `Strong` | tak | Ordered | `id(owner) < id(target)` |
| `Weak` | nie | — | tylko `ArenaRef`. Obserwacja może zawieść |
| `Back` | tak | Backward | tylko `Ref`. `id(owner) > id(target)` |

Pozostałe liczone lease'y, nie będące uchwytami:

| Źródło | Owner | Klasa |
|---|---|---|
| `RegisterStrongRoot` po `ArenaCreateDynamic` | Lexical / Dynamic / ScopedTemporary (result sink) | Ordered lub External. Cel jest świeży, więc ma maksymalne id |
| `root_strong_if_dynamic` (kopie wartości z obiektem) | owner kopii | Ordered **lub Backward** (hidden backward lease, §7.3) |
| observation pin | ScopedObservation | External |
| uchwyt tymczasowy (in-flight) | ScopedTemporary | External |

Krawędzie grafu to pary `owner → target` dla lease'ów z `DynamicOwner`. Lease'y pozostałych klas są **zewnętrzne** dla D. `rc(n)` to liczba wszystkich liczonych lease'ów z `target = n` (I3).

### 5.3 Niezmienniki strukturalne

| # | Niezmiennik |
|---|---|
| **L0** | brak self-lease (§5.1) |
| **I1** | lease `Strong`/`RegisterStrongRoot` z `DynamicOwner(o)` ma `id(o) < id(target)` |
| **I2′** | każdy cykl liczonych krawędzi leży w D i zawiera Backward lease. *Dowód:* źródła nie-D nie mają krawędzi wchodzących (`retain_strong` wymaga celu dynamicznego). W cyklu ⊆ D suma przyrostów id wynosi 0, więc istnieje krawędź malejąca. L0 wyklucza cykl jednoelementowy |
| **I3** | `rc(n)` = liczba liczonych lease'ów z celem `n` |
| **I5′** | cel każdego niepustego `Ref` oraz każdego Backward lease należy do `D_free` |
| **Conf** | §5.4 |
| **I6** | arena w stanie `Draining`, `AwaitingChildren` lub `Dead` nie przyjmuje `retain_strong` ani upgrade |
| **I12** | niepusty `Ref` nie ma `RefKind::Weak` |

### 5.4 Conf — zamknięcie aren DynamicScoped

```text
Lifetime(x)  = przedział czasu życia ownera x
Scope(L)     = właściciele, których Lifetime ⊆ Lifetime(L):
               LexicalOwner(L) i leksykalnych potomków L,
               DynamicOwner(b) dla b ∈ D_sc z parent(b) ∈ Scope(L),
               ScopedTemporary(s) i ScopedObservation(s) dla s zagnieżdżonych w L

Conf:  ∀ counted lease (owner → B), B ∈ D_sc, parent(B) = L :  owner ∈ Scope(L)
```

Dla tymczasowych lease'ów i obserwacji nie wystarczy, że powstały w czasie życia L. MUSZĄ zostać zwolnione przed finalizacją L (`LeaseLifetime ⊆ Lifetime(L)`). `DynamicOwner(f)` z `f ∈ D_free` nigdy nie należy do `Scope(L)`.

**Lemat S1.** Przy Conf, I2′ i I5′ żaden cykl liczonych krawędzi nie zawiera areny z `D_sc`.
*Dowód.* Krawędź wchodząca do `B ∈ D_sc` w cyklu ma ownera dynamicznego w `Scope(parent(B))`, czyli należącego do `D_sc`. Indukcyjnie po cyklu wszystkie jego węzły należą do `D_sc`. Z I2′ cykl zawiera Backward lease, którego cel należy do `D_sc`, co przeczy I5′. ∎

**Lemat S2.** Przy Conf i S1 `pop(L)` niszczy wszystkie areny `D_sc` z rodzicem L wyłącznie przez RC i worklistę (§10.1), bez kolektora.
*Dowód.* W chwili finalizacji L wszystkie lease'y do tych aren mają ownerów, których Lifetime już się zakończył (LexicalOwner L po dropach L, potomkowie, temporaries, obserwacje), albo ownerów z `D_sc` pod L. Podgraf `D_sc` pod L jest acykliczny (S1) i nie ma krawędzi z zewnątrz, więc RC sprowadza go do zera. ∎

**Egzekwowanie.**

1. **Planner (gwarancja główna).** Confinement proof dla `LifetimeDomain::LexicalScope` MUSI obejmować wszystkich potencjalnych ownerów lease'ów: pola i kontenery dowolnych aren, hidden ownership leases (`root_object_arena`), observation guards, tymczasowe uchwyty przekazywane poza zakres oraz `AdaptivePublication` (§6.1). Reguła **P3**: jeśli przepływ (provenance) może utworzyć lease od ownera spoza `Scope(L)` do grupy planowanej jako `LexicalScope(L)`, grupa przechodzi do `Program` (`D_free`). Propagacja trwa do fixed point. P3 **może** zmienić placement programów, które dziś działają (np. tymczasowy lease Free → Scoped zwalniany przed `pop`). Zmianę trzeba zmierzyć. **[AUDYT A2]**
2. **Runtime (obrona w głąb).** Przy atrybucji lease do `B ∈ D_sc`:
   ```rust
   assert!(owner_is_confined_to(owner, parent(B)), "counted lease escapes scoped arena (planner bug)");
   ```
   Dla `LexicalOwner`/`DynamicOwner` sprawdzenie to `is_ancestor_or_self(parent(B), owner_arena)` (O(depth)). Dla `ScopedTemporary`/`ScopedObservation` runtime nie zna `scope`, więc warunek jest **statycznym obowiązkiem plannera i weryfikatora MIR**, a w `debug-runtime` sprawdza go ledger (§11.1): lease zwolniony po finalizacji L to błąd.
3. **Audyt:** licznik `scoped_escape_attempts` w `BORK_LEASE_AUDIT` (§11.2).

Naruszenie asercji to **błąd kompilatora**. Poprawny program użytkownika NIE MOŻE prowadzić do panic: planner wybiera `D_free` albo odrzuca program statycznie.

### 5.5 Protokół lease'ów i T1

Model logiczny (oracle, §11.3) operuje na:

```text
Acquire(owner, target)      // rc += 1
Release(owner, target)      // rc -= 1
Clone(owner, target)        // = Acquire dla tego samego ownera
Transfer(old, new, target)  // zmiana ownera, rc bez zmian
```

**Punkty atrybucji** (runtime zna ownera i cel): `bork_ref_create*` (source), `bork_ref_store*`/`rehome*` (destination owner), `register_strong_root(owner)`, `root_strong_if_dynamic(owner)`, `register_observation_drop(owner)`.

**T1 (kontrakt transferów).** Zmiana ownera liczonego lease jest dozwolona wyłącznie jako:

- (a) `MoveOut`/`SlotTake`: `DynamicOwner`/`LexicalOwner` → `ScopedTemporary`. Chroniony tymczasowy root nie zmniejsza osiągalności celu ani jego zależności;
- (b) `Store`/`Rehome`/`StoreTake`: realizowane jako `Acquire(new) ; Release(old)` (retain-before-release, jak dziś w `refs.rs::store`).

Bitowy zapis `RefHandle` do slotu innego ownera jest zabroniony. Wyjątek: kopia w obrębie jednej areny, której źródło jest zerowane przed najbliższym safepointem (np. `Buf` grow).

**Lemat zdarzeń.** Każda operacja, która może spowodować utratę osiągalności, generuje `Release` na celu usuwanej krawędzi:

- `Store` (b) i drop to jawny `Release`;
- (a) nie zmniejsza osiągalności;
- zniszczenie areny wykonuje `Release` dla każdego jej lease'u (drop glue).

Przyszła optymalizacja, która wprowadzi transfer bez `Acquire;Release`, MUSI generować równoważne powiadomienie kandydata. **[AUDYT A1]** Stan `main`: `MoveOut` celuje wyłącznie w lokal (`src/mir/build/refs.rs`).

### 5.6 Cykl życia obserwacji (O1)

```text
Unregistered → Released
Unregistered → Registered → Released
```

Zwolnienie (jawne `ObservationRelease` lub drop registry) MUSI **konsumować** slot:

```rust
fn release_observation_slot(o: &mut RefObservation) {
    let old = std::mem::replace(o, RefObservation::none());
    if !old.guard.is_null() { release_strong_internal(old.guard); }
}
```

Ponowny cleanup slotu w stanie `Released` nie wykonuje release. To poprawka istniejącego kodu: `release_observation` (`refs.rs`) i `bork_ref_release_observation_ptr` nie zerują slotu, a `drop_observation_runtime` czyta go bez zerowania. Jawny `ObservationRelease` (`src/mir/build/own.rs`) oraz drop zarejestrowany przez `ObservationRegister` (`src/codegen/llvm/lower.rs`) mogą więc zwolnić ten sam guard dwa razy. Poprawka jest niezależna od `Ref`. **[AUDYT A3]**: czy istnieje ścieżka MIR z rejestracją, jawnym release i dropem tego samego slotu.

---

## 6. Kompilator

### 6.1 Planner

- **P1′.** `AdaptivePublication` jest rodzajem ucieczki propagowanym przez provenance analysis, a nie tylko przez typ slotu. Każdy przepływ wartości (bezpośredni, przez konwersję, generyk, enum, kontener albo closure) do operacji `adaptive` unieważnia confinement proof celu, więc cel trafia do `Program` (`D_free`).
- **P3.** §5.4.
- Stan obecny upraszcza P1′: argumenty wywołań i zwracane `ArenaRef` są już `Program`. Przyszłe interproceduralne escape summaries MUSZĄ przenosić `AdaptivePublication`.

### 6.2 MIR

| Zmiana | Opis |
|---|---|
| `RefOp::{Create, Store, Rehome}` + `adaptive: bool` | z typu slotu docelowego. Weryfikator odrzuca klasyfikującą `RefOp` bez jawnej flagi |
| `StmtKind::CollectionSafepoint` | §8.4. Lowering: `if pending_flag { bork_gc_poll() }` |
| weryfikator | SP (§8.4), T1 (§5.5), O1 (§5.6) |

Miejsca reklasyfikacji w codegen (stan `main`) dostają `adaptive` z typu: `lower.rs` (`RefOp`), `value_ops.rs` (closure copy, enum copy, kopie elementów), `buf.rs`, `ref_ops.rs`, `mir/build/{own,place,refs,stmt}.rs`. **[AUDYT A1]**

### 6.3 Runtime ABI

| Entry point | Zmiana |
|---|---|
| `bork_ref_create_adaptive(_out)`, `bork_ref_store_take_adaptive(_ptr)`, `bork_ref_rehome_adaptive(_out)` | nowe. Wołają `validate_adaptive_target` i `classify(.., adaptive = true)` |
| `bork_ref_{clone_same_owner, move, drop, observe, equal, is_none}` | bez zmian. `Back` traktowany jak `Strong` |
| `bork_ref_release_observation_ptr`, drop obserwacji | konsumujące (O1) |
| `bork_gc_poll()` | safepoint (§8.4) |
| `bork_force_collect()` | tylko test harness |
| `RefKind::Back` | nowy wariant `repr(u8)` |

`validate_adaptive_target(target)` MUSI być wykonywane w **każdej** operacji `adaptive`, niezależnie od wynikowego `RefKind` (I5′). Layout `RefHandle` się nie zmienia.

---

## 7. Graf liczonych zależności i bramka

### 7.1 Ślad (trace) i warunki TE / TE+

Drop registry areny jest rozszerzony o **rodzaj glue** (`RefSlot`, `BufRefs`, `VecRefs`, `StrongRoot`, `Observation`, `Enum(id)`, `Closure(id)`). Z niego runtime wywodzi zarówno `drop`, jak i `trace`. `trace(d)` enumeruje lease'y z `DynamicOwner(d)`: uchwyty `Strong`/`Back` oraz wpisy `StrongRoot`. Nie enumeruje `Weak`, `Arena`, `Borrow` ani obserwacji.

Dla zbioru `S ⊆ D`: `Enum(S)` to multizbiór krawędzi zwróconych przez `trace` dla ownerów w S, a `Leases(S)` to multizbiór faktycznych liczonych lease'ów z ownerem w S.

- **TE (safety):** `Enum(S) ⊆ Leases(S)`. Zawyżenie łamie memory safety.
- **TE+ (precyzja):** `Enum(S) = Leases(S)`, każdy lease dokładnie raz. Zaniżenie daje wyłącznie konserwatywną retencję.

Reguły wspierające TE+:

- slot `RefHandle` należy do dokładnie jednego wpisu registry;
- `move` zeruje źródło;
- stare bufory po grow są zerowane;
- blok z zarejestrowanymi slotami nie jest zwalniany do free listy, dopóki istnieje wpis;
- bitowe kopie spoza T1 są zabronione.

**[AUDYT A4]**: weryfikacja ledgerem (§11.1) na całym korpusie.

### 7.2 Bramka backward-edge

```text
domain.backward_seen: bool   // monotoniczne false → true, nigdy nie wraca
przy atrybucji lease (DynamicOwner(o) → t) z id(o) > id(t):
    assert t ∈ D_free           // I5′
    backward_seen = true
```

**Twierdzenie G.** Dopóki `backward_seen == false`, graf liczonych krawędzi jest acykliczny (I2′), więc arena-level RC jest kompletne, a kolektor nie jest potrzebny.

**Twierdzenie G2.** Martwy cykl może powstać tylko po przełączeniu bramki, więc buforowanie kandydatów od chwili przełączenia nie gubi zdarzeń.

Gwarancja dla programów bez backward leases: **nie wymagają uruchamiania kolektora**. Brak regresji wydajności i identyczność zachowania istniejącego korpusu (koszt warunków, nowy allocator, zmieniona kolejność niszczenia) trzeba potwierdzić testami i benchmarkami (§13).

### 7.3 Hidden backward leases

`root_strong_if_dynamic` może utworzyć Backward lease bez `Ref`.

- **Cel normatywny:** zwykły kod bez `Ref` nie wymaga cycle collection.
- **Warunek implementacyjny:** wszystkie liczone zależności bez `Ref` zachowują udowodnioną acykliczność.

Procedura: najpierw audyt (§11.2, liczniki `hidden_backward_leases`), potem decyzja **[DECYZJA D3]** spośród:

- poprawka placementu;
- poprawka granic ownership;
- zmiana mechanizmu hidden ownership;
- statyczne odrzucenie przepływu;
- świadome rozszerzenie zakresu kolektora.

Zamiana hidden lease na Weak **nie** jest dopuszczalna bez dowodu, że nie prowadzi do UAF bezpośredniego uchwytu obiektu.

---

## 8. Osiągalność, safety i safepointy

### 8.1 Definicje

```text
internal_S(n)    = |{ e ∈ Enum(S) : e.target = n }|
external_S(n)    = rc(n) − internal_S(n)
BoundaryRoots(S) = { n ∈ S | external_S(n) > 0 }
Reachable(S)     = closure(BoundaryRoots(S), Enum(S))
Garbage(S)       = S − Reachable(S)
```

BoundaryRoots nie muszą być prawdziwymi rootami. Mogą je utrzymywać martwe areny spoza S, co jest bezpieczne, ale konserwatywne.

### 8.2 Safety

**Lemat Safety.** TE ⇒ `Garbage(S) ∩ Live = ∅`.
*Dowód.* Niech `n ∈ S` będzie osiągalny i niech P będzie ścieżką od prawdziwego rootu do n. Wybierzmy na P **ostatnią** krawędź `e = (u → v)` nienależącą do `Enum(S)`. Taka krawędź istnieje, bo pierwsza krawędź P wychodzi od rootu, czyli spoza D. Lease e nie został odjęty, więc `external_S(v) > 0`, a stąd `v ∈ BoundaryRoots(S)`. Pozostała część P od v do n składa się z krawędzi z `Enum(S)` o węzłach w S, więc `n ∈ Reachable(S)`. ∎

### 8.3 Precyzja

**Lemat Precision.** TE+ i `S = D` ⇒ `Garbage(D) = D − Live`.
*Dowód.* Przy TE+ `external_D(n)` > 0 dokładnie wtedy, gdy n ma lease spoza D (root, leksykalny, temporary, obserwacja). Domknięcie po wszystkich krawędziach D jest więc dokładnie zbiorem osiągalnym. ∎

### 8.4 SP — warunek safepointu

Kolekcja (każda polityka, także `force_collect`) jest dozwolona **wyłącznie** w `CollectionSafepoint` spełniającym:

> **SP.** Ochrona zależy od rodzaju wartości:
>
> - **Bezpośredni dostęp do payloadu** (udana obserwacja, borrow i mutable borrow, bezpośrednie uchwyty obiektów klas, observation guards, wskaźniki do pól i buforów kontenerów, wartości zwracane między regionami, wartości w trakcie materializacji), jeśli może zostać użyty po safepoincie, ma udowodnioną **ścieżkę ochrony** areny: external counted lease, observation pin, counted edge od innego chronionego obiektu, ukryty ownership root albo inny istniejący niezmiennik lifetime.
> - **Strong i Back** chronią się same: mają własny liczony lease.
> - **Arena i Borrow** są chronione strukturalnie (ta sama arena lub przodek).
> - **Weak** nie wymaga ochrony celu. Wystarczy bezpieczna inspekcja metadanych (`weak_count`, kontrolka żyje, §10.2). Pole `object` może być po kolekcji nieaktualne, więc wolno go użyć wyłącznie po udanej obserwacji, a ochrony wymaga ona i dostęp do payloadu, nie sam uchwyt.
>
> Wymaganie ochrony celu dla każdego Weak byłoby błędem: lokalny Weak po backedge pętli może wskazywać cykl bez rootu, więc SP byłby niespełnialny, a spięcie celu blokowałoby kolekcję tego cyklu.
>
> Dodatkowo: brak otwartego okna T1 (bitowa kopia przed zerowaniem), żadna obserwacja nie jest w stanie przejściowym O1, żaden obiekt nie jest w trakcie konstrukcji, w runtime nie trwa `drain` ani `destroy_set` (`in_destruction == false`), i nie ma aktywnego `borrow_mut` `RuntimeState`.

SP nie wymaga pinowania każdego wskaźnika ani stack maps. Kompilator wykorzystuje istniejące dowody ownership i borrow.

Kolekcja **nie** jest uruchamiana wewnątrz `bork_arena_pop` ani `bork_arena_reset`, bo granice życia aren nie są automatycznie safepointami.

**Emisja (MVP):**

- na granicy instrukcji bezpośrednio po `RegionExit`/`RegionReset` regionów blokowych;
- na **każdym** loop backedge (pętla bez alokacji nie ma regionu);
- przed `return`;
- na wejściu funkcji zawierających wywołania (rekursja).

Weryfikator MIR jest źródłem prawdy co do SP. **[AUDYT A5]**

Hoisting pollu poza pętlę jest dozwolony tylko wtedy, gdy przed wejściem do pętli nie ma pending work, pending work zostało w całości obsłużone albo wewnątrz pętli zachowany jest okresowy poll.

---

## 9. Polityki kolekcji

### 9.1 Wspólny kontrakt

```rust
enum Policy { RPure(Trial), RHybrid(Trial, Budget), T(MarkSweep) }   // statyczny dispatch

trait CyclePolicy {
    fn on_gate_open(&mut self);
    fn on_create(&mut self, a: ArenaId);              // T: dodaj do zbioru D
    fn on_decrement_nonzero(&mut self, a: ArenaId);   // R: buforuj; T: licznik pracy
    fn on_destroy(&mut self, a: ArenaId);
    fn has_pending(&self) -> bool;
    fn collect(&mut self, rt: &mut Runtime, mode: Mode);  // Mode: Incremental | Full
}
```

- Polityka jest wybierana raz, przy inicjalizacji domeny: `BORK_ADAPTIVE_GC=rc|rc-hybrid|tracing`. Kod skompilowany jest identyczny.
- Wspólne metadane: `rc`, `weak`, `state`, flagi, drop/trace registry.
- Metadane specyficzne: R ma bit `buffered` i bufor, T ma członkostwo w D. Oba używają side-table (`trial`, kolory/marki) alokowanej na czas kolekcji.
- `force_collect()` = `collect(Full)`, czyli pełny count-rooted mark-sweep (§9.3) w obu politykach.

### 9.2 Polityka R — candidate-based trial deletion

```text
on_decrement_nonzero(a):           // tylko a ∈ D, tylko po bramce
    if !buffered(a): buffered(a) = true; next.push(token(a))
    if next.len() > CAP: request_full_collection()     // overflow: NIE odrzucamy wpisów
    request_collection()

collect(Incremental):
    batch = take(&mut next)                            // nowe zdarzenia → nowa generacja
    for tok in batch: if alive(tok): buffered(a(tok)) = false   // pełny token (index+generation)
    S = ForwardClosure(alive(batch))                   // iteracyjnie, po Enum
    destroy_set(Garbage(S))                            // §10.2
```

**Coverage invariant (CI).** Na stabilnym safepoincie, po zakończeniu kaskad RC:

```text
ResidualGarbage ⊆ ForwardClosure(Pending)
```

gdzie `ResidualGarbage` to martwe areny D, które przetrwały RC, a `Pending` to wpisy bufora (wszystkich generacji).

*Utrzymanie CI* (szkic do formalizacji w oracle):

1. Przed bramką graf jest acykliczny, więc `ResidualGarbage = ∅`.
2. Dodanie krawędzi nie zmniejsza osiągalności.
3. Usunięcie krawędzi `(u → t)` może zmniejszyć osiągalność tylko w podgrafie osiągalnym z t.
4. Jeśli `rc(t)` pozostaje > 0, t trafia do bufora (Lemat zdarzeń), więc nowe martwe węzły są w `ForwardClosure(t)`.
5. Jeśli t ginie, jego dropy wykonują `Release` dla jego krawędzi i stosujemy krok 3–5 rekurencyjnie (worklista).
6. `MoveOut` do chronionego temporary nie zmniejsza osiągalności.
7. Kandydaci generowani podczas kolekcji trafiają do następnej generacji.
8. Wpisy usuwane z bufora dotyczą wyłącznie aren zniszczonych (sprawdzenie pełnego tokenu). Żywego kandydata nie usuwa się bez analizy.
9. Wskrzeszenie przez Weak upgrade (§3.5) zmniejsza `ResidualGarbage`.

**Twierdzenie R (kompletność jednej kolekcji).** CI, TE+ i batch = cały bufor ⇒ `Garbage(S) = ResidualGarbage`.
*Dowód.* Weźmy martwy węzeł `n ∈ S`. Każdy liczony lease do n pochodzi od martwego ownera, bo żywy owner czyniłby n osiągalnym, a temporaries i obserwacje są żywymi rootami. Martwy owner nie zniszczony przez RC należy do `ResidualGarbage ⊆ S` (CI). Przy TE+ `internal_S(n) = rc(n)`, więc martwe węzły nie są BoundaryRoots i nie są osiągalne z żywych. Stąd `Garbage(S) ⊇ ResidualGarbage`. Lemat Safety daje inkluzję odwrotną. ∎

Przy częściowym batchu (limit rozmiaru) kompletność wymaga wielu kolekcji. Każda zmniejsza `ResidualGarbage`, a fixed point osiąga `collect(Full)`.

**Złożoność:** O(|S| + |Enum(S)|) na kolekcję. Przy powtarzanych dekrementacjach dużego żywego grafu N pesymistycznie O(k·N). Brak gwarancji kosztu zamortyzowanego.

### 9.3 Polityka T — count-rooted mark-sweep

```text
collect(Full | Incremental):
    S = snapshot(D)                                  // zamrożony; zmiany członkostwa → następna kolekcja
    trial[n] = rc(n) for n ∈ S
    for n ∈ S: for (n → t) ∈ trace(n), t ∈ S: trial[t] -= 1
    roots = { n ∈ S | trial[n] > 0 }
    mark z roots po trace w S (iteracyjnie)
    destroy_set(S − marked)
```

- Kompletna w jednym przebiegu (Lemat Precision).
- Złożoność O(|D| + |E_D|) na kolekcję.
- Mutator nie płaci za bufor, tylko zwiększa licznik pracy.
- Opóźnia reclaim do triggera.

### 9.4 Polityka R-hybrid

R z budżetem: gdy praca R od ostatniej kolekcji `Full` przekroczy `β·(|D| + |E_D|)`, następna kolekcja jest `Full`. To **heurystyka**. Ogranicza liczbę lokalnych analiz między kolekcjami pełnymi, ale nie daje samodzielnej gwarancji stałego kosztu zamortyzowanego. W benchmarkach porównawczych czysta R (`RPure`) MUSI być dostępna osobno. **[DECYZJA D5]**

---

## 10. Destruction engine

### 10.1 Worklista (zastępuje rekurencyjny `destroy_control`)

```text
Phase(a) ∈ { Alive, Draining, AwaitingChildren, Dead }
pending: VecDeque<Task>;  Task = RunDrops(a) | Finalize(a)

release(t):
    rc(t) -= 1
    if phase(t) ∈ {Draining, AwaitingChildren}: return
    if rc(t) == 0:
        pending.push_back(RunDrops(t))
        if !in_destruction { drain() }
    else if backward_seen && t ∈ D:
        policy.on_decrement_nonzero(t)

drain():
    in_destruction = true
    while let Some(task) = pending.pop_front():
        RunDrops(a):
            phase(a) = Draining
            for e in take(drops(a)).rev(): e.drop()
            pending.push_back(Finalize(a))
        Finalize(a):
            if live_scoped_children(a) > 0: phase(a) = AwaitingChildren; continue
            recycle_payload(a); phase(a) = Dead
            if mode(a) == Scoped:
                p = parent(a); p.live_scoped_children -= 1
                if phase(p) == AwaitingChildren && p.live_scoped_children == 0:
                    pending.push_back(Finalize(p))
            if weak_count(a) == 0: free_control(a)
    assert!(no arena in AwaitingChildren)   // odpowiednik „scoped dynamic child outlived its parent”
    in_destruction = false
```

- Głębokość stosu O(1).
- `bork_arena_pop(L)` wraca dopiero po pełnym `drain`, więc dla kodu skompilowanego L jest zniszczona, tak jak dziś.
- Kolejność niszczenia może się różnić od dzisiejszej, co trzeba sprawdzić na korpusie. **[AUDYT A7]**

### 10.2 `destroy_set(G)` — transakcja

| Faza | Działanie | Wymaganie |
|---|---|---|
| 0 | `assert!(!in_destruction)`, `in_destruction = true`, `policy.detach(G)` | brak reentrancy |
| 1 | ∀a∈G: `phase = Draining`; **pin metadanych** (`weak_count += 1`, z `checked_add`) | kontrolki G żyją, dopóki dropy G mogą wykonywać release do nich |
| 2 | wszystkie dropy G. Release do celu w G tylko dekrementuje. Cel spoza G, który zejdzie do 0, trafia do `external_pending` **bez przetwarzania** | brak przeplatania z kaskadą zewnętrzną |
| 3 | ∀a∈G: `assert!(rc(a) == 0)`. W trybie ledger: brak lease z ownerem ∈ G | weryfikacja |
| 4 | ∀a∈G: `recycle_payload`, `phase = Dead`. Kolejność dowolna, bo G ∩ D_sc = ∅ (S1). Kontrolka zostaje, dopóki `weak_count > 0`, więc Weak na zebraną arenę obserwuje `None` bez dostępu do zwolnionej pamięci | payload po wszystkich dropach (D1) |
| 5 | zdjęcie pinów z fazy 1 (może zwolnić kontrolki), potem `drain(external_pending)` (§10.1), `in_destruction = false` | — |

Pin metadanych z fazy 1 to mechanizm implementacyjny. **Nie** jest semantyczną referencją Weak: nie jest obserwowalny przez program (`weakCount` nie jest wywoływany w trakcie destrukcji, bo drop glue nie zawiera kodu użytkownika), jest zawsze rozliczony i jest ewidencjonowany w ledgerze jako osobna klasa.

**Niezmienniki D1–D4:**

- D1: payload jest odzyskiwany dopiero po wszystkich dropach jego areny;
- D2: kontrolka żyje, dopóki możliwy jest release do niej oraz dopóki istnieje Weak; payload i metadane są zwalniane w różnych momentach;
- D3: brak kolekcji i brak `destroy_set` przy `in_destruction`;
- D4: drop glue nie zawiera `CollectionSafepoint`.

---

## 11. Weryfikacja

### 11.1 Debug lease ledger (`debug-runtime`)

```rust
struct DebugLease { id: LeaseId, owner: LeaseOwner, target: ArenaId, class: LeaseClass }
```

- Każdy `retain_strong` lub pin dostaje `LeaseId` w punkcie atrybucji. `Transfer` aktualizuje ownera, `release` usuwa wpis.
- Na każdym safepoincie w trybie testowym porównujemy **multizbiory** `Enum(D)` i `{l ∈ ledger | owner ∈ D}` (TE+). Asercja `trial ≥ 0` nie wystarcza.
- Sprawdzane są też L0, I1, I5′, Conf (temporaries zwolnione przed finalizacją scope) i O1.
- Ledger nie istnieje w release runtime.

### 11.2 `BORK_LEASE_AUDIT=1`

Liczniki: `ordered_leases`, `adaptive_backward_leases`, `hidden_backward_leases`, `external_leases`, `observation_pins`, `self_lease_attempts`, `scoped_escape_attempts`. W trybie audytu asercje L0 i Conf raportują zamiast przerywać.

### 11.3 Trzy poziomy testów

- **A — oracle grafowy:** niezależny model (węzły = areny, krawędzie = lease'y z ownerem, jawne rooty, operacje `Acquire/Release/Transfer/Clone`, observation, hidden lease, losowa kolejność niszczenia). Po każdym kroku sprawdzamy CI. Po `collect` porównujemy z osiągalnością.
- **B — testy różnicowe runtime:** ta sama sekwencja operacji przez T (referencyjny), R-pure i R-hybrid. Po `force_collect` zbiór żywych aren każdego runtime MUSI być równy osiągalności w jego własnym grafie i rootach. Zbiory różnych runtime muszą być równe tylko wtedy, gdy ich wyniki obserwacji były zgodne. Obserwacje przed kolekcją mogą legalnie się różnić (§3.5). Tryb `BORK_ADAPTIVE_GC_EAGER=1` wykonuje kolekcję na każdym safepoincie.
- **C — programy Bork:** parent/child, cache graphs, cykle, duże grupy, kontenery (`Vec`/`Buf`/`SegVec` z `Ref`), enumy, closure, generyki, Weak upgrade, cały istniejący korpus `programs/build/**` (0% `Ref`).

Obowiązkowe przypadki: przykłady §3.4, cykl `A -Back→ B -Strong→ C -Strong→ A` z rootem tylko do C, łańcuch 10⁶ (worklista), upgrade w guardzie podczas kolekcji, Weak żywy za backedgem pętli wskazujący cykl bez rootu (kolekcja zbiera cykl, po czym `if val` daje `None`, a `IsNone` i `Eq` działają bez UAF), konwersje §3.3 (w tym wygasły Weak i generyk), próba publikacji scoped (oczekiwany błąd kompilacji lub zmiana placementu), podwójny cleanup obserwacji (O1).

---

## 12. Plan wdrożenia

| Krok | Zakres | Zależności | Niezależny od Ref |
|---|---|---|---|
| **M0** | Akceptacja RFC i decyzji D1–D8 | — | — |
| **M1** | Oracle grafowy + generator (§11.3 A) | M0 | tak |
| **M2** | Runtime hardening: worklista (§10.1), konsumujące O1, atrybucja ownerów, L0/I1/Conf asercje, bramka, `BORK_LEASE_AUDIT`, ledger | — | **tak** |
| **M3** | `Ref<T>`: typeck, P1′/P3 w plannerze, `adaptive` w MIR, entrypointy, `RefKind::Back`, `validate_adaptive_target` | M2, **Type System Project #8** | — |
| **M4** | Trace glue (rodzaje glue w registry), weryfikacja TE+ na korpusie | M2 | częściowo |
| **M5** | `CollectionSafepoint` + weryfikator SP + `bork_gc_poll` | M3 | — |
| **M6** | Polityka T + `destroy_set` + `force_collect` + EAGER — **koniec minimalnego bezpiecznego MVP** | M4, M5 | — |
| M7 | Polityka R-pure (generacje, overflow → full), R-hybrid | M6 | — |
| M8 | SmallArena + slab kontrolek | — (równolegle) | **tak** |
| M9 | Triggery (pressure / progress / active drain), benchmarki (§13) | M7, M8 | — |
| M10 | Statyczny filtr na grafie allocation groups, testowany różnicowo vs bramka | M9 | — |
| M11 | Opcjonalnie: tło dla zwalniania spanów, incremental, transfer domen | M10 | — |

### 12.1 Triggery i progress (M9)

```text
pressure:  work ≥ work_threshold
           work = bajty zaalokowane w D / c + liczba nonzero decrements po bramce
progress:  pending_since ≠ NONE && safepoints − pending_since ≥ K   → wejście w active drain
active:    w trybie active drain kolekcja na KAŻDYM kolejnym safepoincie, aż has_pending() == false
forced:    force_collect()
```

- **Pending work nie może zostać utracone.** Kolekcja pobiera bieżącą generację, a po zakończeniu stan pending wynika z `has_pending()` (w tym z kandydatów wygenerowanych podczas `destroy_set`), a nie z bezwarunkowego zerowania.
- **Gwarancja progress P.** Jeśli bramka jest aktywna, a graf ustabilizował się (brak dalszych mutacji tworzących lub usuwających krawędzie do rozważanych aren), to areny martwe w chwili stabilizacji zostają odzyskane najpóźniej po `K + c` safepointach, gdzie `c` to liczba dodatkowych kolekcji w active drain (`c = 0` dla T i R z batchem = cały bufor, wg Twierdzenia R).
- Gwarancja nie obejmuje obiektów, które w międzyczasie legalnie znów stały się osiągalne (§3.5), ani programów kończących się wcześniej. Pamięć domeny wraca przy jej zakończeniu.
- Program wykonujący nieskończenie wiele kroków przechodzi przez nieskończenie wiele safepointów, bo safepoint jest na każdym backedge i przy każdym return (§8.4).

---

## 13. Macierz benchmarków

Osie niezależne: **allocator** {Paged, SmallArena} × **polityka** {bramka nieaktywna / brak Ref, R-pure, R-hybrid, T}.

| Workload | Cel |
|---|---|
| `arena_baseline`, `ref_baseline` | brak regresji ścieżek bez Ref |
| `ref_graph_1m` | fragmentacja i metadane dzisiejszych aren dynamicznych (Paged vs Small) |
| `adaptive_mixed` 0 / 1 / 5 / 10 / 50 / 100 % | koszt proporcjonalny do użycia Ref |
| `adaptive_chain`, `adaptive_fanout`, `adaptive_cycles`, `adaptive_scc` (duże SCC) | kształty grafów |
| `adaptive_churn`, churn bez alokacji | trigger pressure vs progress |
| `last_root_then_idle_loop` | progress bez alokacji (backedge safepoints) |
| `repeat_decrement_big_live_graph` | adversarial dla R (O(k·N)) |
| `small_dead_cycle_in_big_graph`, `many_small_cycles` | R vs T |
| `weak_observation_heavy` | koszt i zmienność obserwacji (§3.5) |
| `long_cascade` (10⁶) | worklista |
| `adaptive_large_group_retention` | retencja dużych construction groups (§4.3) |
| `survivors_1 / 1000 / 10000` (#108) | pamięć holderów, retained pages, peak i steady state, proporcje żywe/martwe, powtarzane rundy |

**Metryki:**

- czas wykonania, throughput;
- peak RSS, live/reserved bytes, metadane;
- latencja alokacji i aktualizacji referencji;
- liczba i koszt kolekcji (osobno: analiza, `destroy_set`, reclaim payloadu);
- P50/P95/P99/max pauz;
- reclamation latency (w safepointach i czasie);
- liczba backward leases.

---

## 14. Mapowanie issues #106–#125

**[WYMAGA WERYFIKACJI]** Treść #106, #108, #118 i #122 jest znana ze streszczenia recenzenta. Pozostałe issues tylko z tytułów. Mapowanie jest propozycją do sprawdzenia przez właściciela.

| Issue | Temat | Nowa architektura | Proponowany status |
|---|---|---|---|
| #106 | formalna semantyka | §3, §5. Wymagania (niezależny holder, kolekcja rootless cycles, zwykły ArenaRef nie adoptuje, `toRef`, expired targets, kandydat nie przez target) pokryte przez §3.2–§3.5 | przepisać na RFC 0008 |
| #107 | relokowalna tożsamość | odrzucone (§15) | zamknąć jako *superseded* |
| #108 | placement i bounded retention | eager placement + SmallArena (§4.2), benchmarki survivors (§13) | przepisać zakres |
| #113 | stabilna tożsamość i ABI | tożsamość = stabilny adres. ABI: §6.3 | przepisać (ABI) |
| #114 | relocation metadata | odrzucone | *superseded* |
| #115 | reverse candidate registry | zastąpione przez count-rooted roots i bufor kandydatów (§9) | *superseded* |
| #116 | pinning, borrow barriers | niepotrzebne bez relokacji. Ochrona przez SP (§8.4) | *superseded* / część M5 |
| #117 | wybór adoptującego właściciela | niepotrzebne (adopcja emergentna z RC) | *superseded* |
| #118 | last-strong handoff | ta sama relacja Live bez handoffu (§3.2) | *superseded* |
| #119 | fizyczna relokacja | odrzucone | *superseded* |
| #120 | reklasyfikacja referencji | `classify(.., adaptive)` i rehome (§5.2, §6.2) | przepisać |
| #121 | packing ocalałych | zastąpione przez SmallArena | *superseded* |
| #122 | SCC, cykle, wielu adoptujących | `Garbage(S)`, R i T (§8–§9). SCC tylko w dowodach | przepisać |
| #123 | integration tests | §11.3 | przepisać |
| #124 | performance | §13 | przepisać |
| #125 | thread safety | izolowane domeny. Brak współdzielenia w MVP (§1.2) | przepisać, odroczyć |
| #109–#112 | nieznane | — | **do weryfikacji** |

Zmiana issues następuje dopiero po akceptacji RFC przez właściciela.

---

## 15. Odrzucone koncepcje

| Koncepcja | Powód odrzucenia |
|---|---|
| Fizyczna promocja Arena → Adaptive Heap | unieważnia `object` we wszystkich aliasach (Weak po promocji widzi `None`), wymaga domknięcia po krawędziach `Arena`/owned, nie da się przeklasyfikować `Borrow` do przodka leksykalnego, psuje `DropEntry.value` i nagłówki `Vec` (pole `arena`), komplikuje equality, daje stan niespójny przy OOM w trakcie promocji. Narusza istniejącą zasadę „placement przed alokacją” |
| `ObjectControl` / indirekcja / zmiana layoutu `RefHandle` | przy późnej konwersji `ArenaRef → Ref` każdy cel `ArenaRef` musiałby być relokowalny, więc fast path zwykłego `ArenaRef` znika |
| HoldHeap | duplikuje istniejące mechanizmy: observation pin to liczony lease, a stan `Draining` blokuje upgrade. Bez relokacji nie ma okna „rozstrzygania” |
| Reverse index wszystkich referencji | rooty wynikają z liczników (`external_S`), a krawędzie z trace |
| Osobny object-level heap/GC | tworzy mieszane cykle arena–heap niewidoczne dla obu mechanizmów |
| Czysty tracing od zarejestrowanych rootów | wymaga stack maps albo skanowania wszystkich aren leksykalnych (globalny GC). Traci deterministyczne RC dla acyklicznych śmieci |
| Runtime SCC (Tarjan) | niepotrzebne dla poprawności. SCC służy tylko w dowodach |
| Statyczny `may_cycle` (SCC typów) w MVP | graf typów ≠ graf własności (construction groups, współlokacja, hidden leases). Fałszywe `false` łamie kompletność. Przesunięte do M10 na grafie allocation groups |
| Strict Weak semantics | downstream retention (obiekt acykliczny trzymany przez cykl), plus `Eq` i `strongCount` zależne od momentu kolekcji. Pełna deterministyczność wymagałaby kolekcji przy obserwacjach |
| Kolekcja wewnątrz `pop`/`reset` | granice życia aren nie są automatycznie spójnymi safepointami |
| Zamiana hidden leases na Weak bez dowodu | ryzyko UAF bezpośrednich uchwytów obiektów |

---

## 16. Decyzje oczekujące na właściciela projektu

| # | Decyzja | Decyzja właściciela (2026-12-02) |
|---|---|---|
| D1 | Kontrakt obserwacji relaxed (§3.5) | tak |
| D2 | Publiczny builtin `collect()` | nie w MVP. `force_collect()` tylko w harness |
| D3 | Hidden backward leases (§7.3) | najpierw audyt, potem decyzja. Cel: kod bez Ref bez kolektora |
| D4 | `ArenaRef → Ref` dozwolone przy P1′/P3 | tak |
| D5 | Polityki: R-pure i T podstawowe, R-hybrid opcjonalna. Domyślna polityka produkcyjna po benchmarkach | tak |
| D6 | `strongCount`/`weakCount` jako diagnostyka | tak |
| D7 | Domyślny `Ref<T>` jest adaptacyjny; dzisiejszy `Ref` zmienia nazwę na `ArenaRef<T>` (jawny, nieadaptacyjny uchwyt). Pierwszy jawny wybór „siły” referencji przez użytkownika, w kontraście z `docs/references.md` („bez Weak<T>”) | tak (decyzja językowa, patrz D10) |
| D8 | M2 i M8 jako niezależne projekty runtime przed Ref. Gate Type System Project #8 tylko dla M3+ | tak |
| D9 | Język RFC: angielski (repozytorium ma RFC po angielsku) | zaakceptowane. **Tłumaczenie tego dokumentu jest zaległe** i jest śledzone osobno (follow-up do #380) |
| D10 | Zmiana nazw (#400): dzisiejszy `Ref<T>` → `ArenaRef<T>`, `AdapRef<T>` → `Ref<T>`. Rename `ArenaRef` ląduje przed M3 (#386), bez aliasu `Ref`. Korpus jest wtedy w 100% `ArenaRef`; czy bramka §7.2 pozostaje wyłączona, zależy od wyniku audytu D3 (§7.3), bo `root_strong_if_dynamic` może utworzyć Backward lease bez `Ref`. Nazwy runtime (`RefHandle`, `RefKind`) bez zmian | zdecydowane przez właściciela |

## 17. Elementy wymagające audytu przed statusem *Accepted*

| # | Audyt | Metoda | Wynik (2026-12-02) |
|---|---|---|---|
| A1 | T1 i kompletność flagi `adaptive` we wszystkich miejscach reklasyfikacji i intrinsics | przegląd `mir/build`, `codegen/llvm`, weryfikator MIR | **Wynik:** ODROCZONY do #388 (flaga `adaptive` i `RefKind::Back` jeszcze nie istnieją) |
| A2 | Wpływ P3 na placement korpusu | diff `MemoryPlan` przed i po na `programs/**` | **Wynik:** N/A przed P3 (#387). Baseline `MemoryPlan` do zdjęcia w #387 |
| A3 | Podwójny release observation (O1) w dzisiejszym MIR | ledger + przegląd ścieżek `ObservationRelease` | **Wynik:** ZROBIONY: w `mir/build/refs.rs` (`if val`) slot jest rejestrowany (`ObservationRegister`) i nie jest jawnie zwalniany. W `mir/build/own.rs:252` jawny `ObservationRelease` dotyczy slotu bez rejestracji. Nie znaleziono ścieżki MIR z rejestracją i jawnym release tego samego slotu. Poprawka runtime z §5.6 nadal wymagana (obrona w głąb) |
| A4 | TE+ (drop registry = dokładny trace) | ledger na całym korpusie | **Wynik:** ODROCZONY do #385/#389 (ledger) |
| A5 | Emisja safepointów spełniająca SP | weryfikator MIR, testy z EAGER | **Wynik:** ODROCZONY do #390 (safepointy jeszcze nie istnieją) |
| A6 | Rozmiary metadanych | testy `size_of`, benchmark `ref_graph_1m` | **Wynik:** ODROCZONY do #393/#394 (`size_of`, `ref_graph_1m`) |
| A7 | Zmiana kolejności niszczenia przez worklistę | korpus + testy kolejności dropów | **Wynik:** ODROCZONY do #382 (worklista) |
| A8 | Hidden backward leases i scoped escapes | `BORK_LEASE_AUDIT` na korpusie | **Wynik:** ODROCZONY do #385 (`BORK_LEASE_AUDIT`) |
