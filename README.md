# cargo-speedup

Rust derleme süresini iki yoldan kısaltır:

1. **`cargo speedup build`**: Bir düzenleme diğer crate'leri etkileyemiyorsa onları yeniden derlemez. Çok crate'li projelerde asıl kazanç buradadır.
2. **`cargo speedup`**: Cargo ayarlarını projenizde deneyip ölçer, işe yarayanları önerir.

## Gereksiz derlemeleri atlamak

`cargo` yerine `cargo speedup` yazın:

```bash
cargo speedup build
```

`check`, `run` ve `test` de aynı şekilde çalışır. Stable Rust yeterlidir.

Neyin derlendiğini, neyin atlandığını ve nedenini görmek için `--explain` ekleyin:

```text
$ cargo speedup build --explain
  compiled core_lib                   0.1s  no other crate can see the change
  built    app                        0.1s  contains code of its dependencies
  skipped  parser                           nothing it uses changed
  skipped  search                           nothing it uses changed
```

### Canlı gösterim

```bash
./demo.sh
```

Küçük bir workspace üretir, dört farklı düzenleme yapar ve her birini hem `cargo build` hem `cargo speedup build` ile derler. Süreleri, kararların nedenlerini ve iki programın aynı çıktıyı verdiğini gösterir. Yaklaşık bir dakika sürer.

### Sonuçlar

rust-analyzer, 4 çekirdekli Linux, Rust 1.101, `cargo build --bin rust-analyzer`. Medyan, 3 tekrar:

| Düzenleme | `cargo build` | `cargo speedup build` | Kazanç |
|---|---|---|---|
| `syntax`: fonksiyon gövdesi | 18,1 sn | 3,1 sn | %83 |
| `syntax`: yeni private fonksiyon | 17,2 sn | 2,8 sn | %84 |
| `syntax`: yeni private `struct`, `use`, `const` ve fonksiyon | 23,0 sn | 3,0 sn | %87 |
| `base-db`: fonksiyon gövdesi | 15,7 sn | 2,1 sn | %87 |
| `hir-ty` (en büyük crate): fonksiyon gövdesi | 12,9 sn | 6,8 sn | %48 |

**Her değişiklikte kazandırmaz.** Ardışık 16 gerçek commit bütün olarak derlendiğinde toplam 436 sn yerine 407 sn sürdü (%7), çünkü çoğu ortak bir arayüzü gerçekten değiştiriyor. En iyi commit 16,9 yerine 7,3 sn sürdü. Atlanacak crate olmayan commit'lerde iki araç arasındaki fark ölçüm gürültüsü kadar, yaklaşık ±%10. Asıl kazanç küçük düzenle-derle-dene adımlarındadır. Tek crate'li projelerde fayda beklemeyin.

Doğruluk: yukarıdaki bütün derlemelerde ve ripgrep'in 40 commit'inde iki programın denenen komutlardaki çıktısı aynıydı. ripgrep'in kendi testleri de araçla derlenince geçti. Nasıl tekrarlanacağı [Testler](#testler) bölümünde.

### Nasıl çalışır?

Cargo, bir crate değişince ona bağlı bütün crate'leri yeniden derler. Oysa bağlı crate'ler çoğu fonksiyonun yalnızca imzasını görür.

```mermaid
flowchart TD
    A[Cargo bir crate için rustc çağırır] --> B{Crate'in kaynağı veya<br>kullandığı metadata değişti mi?}
    B -- Hayır --> C[Atla: önceki çıktıyı kullan]
    B -- "Yalnızca kaynağı" --> D{Değişikliği başka<br>crate'ler görebilir mi?}
    D -- Hayır --> E[Derle, ama eski metadata'yı koru]
    E --> C2[Üstteki crate'ler değişiklik görmez, atlanır]
    D -- Evet --> F[Normal derle]
    B -- "Kullandığı metadata" --> F
    C2 --> G[Program her zaman yeniden linklenir]
    F --> G
```

"Görebilir mi?" sorusunu yanıtlamak için araç, kaynağın eski ve yeni halini ayrıştırıp karşılaştırır:

- **Görünmez:** sıradan fonksiyon gövdeleri, testler, belge yorumları, dışarıdan ulaşılamayan private fonksiyonlar, tipler, sabitler ve `use` satırları.
- **Görünür:** imzalar, `pub` öğeler, generic / `const` / `async` / `#[inline]` fonksiyonlar, `-> impl Trait`, trait'lerin varsayılan metotları, makrolar, tanınmayan attribute'lar. Bunların adını andığı private öğeler de görünür sayılır. Emin olunamayan her şey buraya girer.

### Bilinmesi gerekenler

- Prototiptir. Yayın derlemelerinde ve CI'da normal `cargo build` kullanın.
- Atlanan crate'lerdeki generic ve inline kodun debug bilgisi ve panic satır numaraları, bir sonraki tam derlemeye kadar eski kalabilir.
- Nadiren, bağlı bir crate'in kullandığı generic kod örneği ortadan kalkar. Linker bunu fark eder ve araç kendiliğinden tam derleme yapar, o derleme normalden uzun sürer.
- Gövdesindeki bir makro çağrısı dışarıyı etkileyen bir `impl` üretiyorsa ve bu, çağrının kendisinden anlaşılmıyorsa değişiklik gözden kaçabilir. Şüphede `cargo build` ile karşılaştırın.
- Linux, macOS ve Windows'ta çalışır, testler üçünde de koşar. Yukarıdaki süreler Linux'tandır. macOS ve Windows'ta yalnızca ripgrep ile denendi: çıktılar aynıydı, kazanç küçüktü (proje zaten 1-3 saniyede derleniyor).
- Düzenlenen crate'i kullanan bir proc macro varsa, o makroyu kullanan crate'ler de yeniden derlenebilir. macOS ve Windows'ta bu hep olur, çünkü linker her dosyaya yeni bir kimlik yazar.
- Yalnızca `opt-level = 0` crate'lerde tam çalışır. Workspace üyesi olmayan bağımlılıklara dokunmaz.
- Private bir `use` ile gelen trait, adı da geçiyorsa, görünür generic bir gövdedeki metot çağrısının anlamını kuramsal olarak değiştirebilir. Araç bunu fark etmez.
- `RUSTC_WORKSPACE_WRAPPER` ile birlikte kullanılamaz. Normal `cargo build` ile dönüşümlü kullanınca workspace crate'leri iki kez derlenir.

## Ayarları denemek

Ayarları tek tek dener, ölçer ve yalnızca işe yarayanları önerir.

### Kullanım

```bash
cargo install --path .
```

Ölçmek istediğiniz projenin içinde:

```bash
cargo speedup
```

Sonucu beğenirseniz `Cargo.toml` ve `.cargo/config.toml` dosyalarına yazdırın:

```bash
cargo speedup apply
```

Sık kullanılan seçenekler (`cargo speedup --help` hepsini gösterir):

| Seçenek | Anlamı |
|---|---|
| `--mode check` / `--mode test` | `cargo build` yerine `cargo check` veya `cargo test --no-run` süresini ölçer |
| `--optimize cold` | Düzenleme sonrası derleme yerine sıfırdan derlemeyi iyileştirir |
| `--edit src/foo.rs` | Denemede düzenlenecek dosyayı seçer |
| `--only mold,line-tables` | Yalnızca bu ayarları dener |
| `-- -p app` | `--` sonrası her derlemede Cargo'ya aktarılır |

### Denenen ayarlar

| Ad | Ne yapar |
|---|---|
| `deps-no-debug` | Bağımlılıklarda debug bilgisini kapatır |
| `line-tables` | Yalnızca satır numaralarını tutar |
| `no-debug` | Debug bilgisini tamamen kapatır |
| `split-debuginfo` | Debug bilgisini binary dışında tutar (Linux) |
| `fast-macros` | Proc macro ve build script'leri optimize eder |
| `mold`, `wild` | Alternatif linker'lar (Linux, kuruluysa) |
| `rust-lld` | Alternatif linker (Windows MSVC) |
| `parallel-frontend`, `cranelift` | Yalnızca `cargo +nightly speedup` ile |

### Nasıl ölçer?

1. Projeyi `target/cargo-speedup/` altına kopyalar. Kaynak dosyalarınız `apply` demedikçe değişmez.
2. Git geçmişinde en sık değişen dosyayı seçer ve her turda içindeki bir fonksiyonu gerçekten değiştirir. `touch` yanıltıcıdır, çünkü içerik aynı kalır.
3. Her ayar için bir temiz derleme yapar, sonra düzenlemeleri mevcut ayarlarınızla **dönüşümlü** derler. Böylece makinenin zamanla yavaşlayıp hızlanması sonucu bozmaz.
4. Kazananları en iyiden başlayarak birleştirir, ek katkısı olmayanı almaz.
5. Seçilen kombinasyonu sıfırdan **yeniden** ölçer. Kazanç tekrarlanmazsa hiçbir şey önermez.

%5'in altındaki veya turların en az beşte dördünde görülmeyen farklar kazanç sayılmaz. Temiz derlemeyi %20'den fazla yavaşlatan ayarlar seçilmez.

### Örnek sonuçlar

4 çekirdekli Linux makine, Rust 1.97, `mold` 2.30. Süreler son kontrol turundandır, temiz derleme tek ölçümdür.

| Proje | Komut | Seçilen | Düzenleme sonrası | Temiz derleme |
|---|---|---|---|---|
| ripgrep | `build` | `no-debug` | 0,98 → 0,89 sn (%9) | 10,8 → 8,2 sn (%24) |
| bat | `build` | `line-tables` | 0,99 → 0,88 sn (%11) | 42,3 → 36,9 sn (%13) |
| axum | `test`, `-p axum` | `line-tables` | 3,29 → 2,88 sn (%12) | 44,3 → 41,4 sn (%7) |

### Bilinen sınırlar

- Uzun sürer: her ayar projeyi sıfırdan derler. Ölçüm sırasında makinede başka ağır iş çalıştırmayın.
- Temiz derleme ayar başına bir kez ölçülür, bu yüzden küçük farkları kesin değildir.
- Yalnızca `dev` profili ve makinenin kendi hedefi desteklenir.
- Workspace dışındaki `path` bağımlılıkları desteklenmez.
- `sccache` gibi sarmalayıcılar ölçüm sırasında kapatılır.
- Linker ayarı `.cargo/config.toml` dosyasına yazılır. Bu dosya repoya giriyorsa ekipteki herkesin (ve CI'ın) o linker'ı kurması gerekir.
- macOS ve Windows'ta yalnızca küçük bir test projesiyle denendi.

## Testler

```bash
cargo test
```

Bütün testleri çalıştırır ve yaklaşık bir dakika sürer. Ağ erişimi yalnızca bağımlılıklar indirilmemişse gerekir.

| Dosya | Test | Neyi doğrular |
|---|---|---|
| `src/*.rs` | 26 birim testi | Aşağıdaki tablo |
| `tests/build.rs` | 6 uçtan uca test | `cargo speedup build` ile derlenen programın `cargo build` ile aynı çıktıyı vermesi |
| `tests/end_to_end.rs` | 3 uçtan uca test | Ayar denemesinin proje dosyalarına dokunmaması, `apply`, geri alma |

Birim testleri:

| Modül | Test | Konu |
|---|---|---|
| `interface` | 8 | Hangi değişikliği diğer crate'ler görebilir, hangisini göremez |
| `search` | 5 | Ölçüm gürültüsünün kazanç sayılmaması, ayarların birleştirilmesi |
| `settings` | 5 | `Cargo.toml` yazarken yorumların ve biçimin korunması |
| `rlib` | 2 | rustc'nin ürettiği kitaplıklarda metadata değiştirme |
| `build`, `cli` | 4 | Seçenekler ve `--explain` çıktısı |
| `wrapper`, `project` | 2 | Güvenli olmayan derleyici ayarlarında geri durma, düzenlenecek dosyanın seçimi |

`tests/build.rs` küçük bir workspace'i (proc macro dahil) iki araçla da derler ve şunları dener:

- fonksiyon gövdesi, `Drop`, generic, `#[inline]`, `const fn`, tip ve `include_str!` değişiklikleri
- yeni private fonksiyon, tip, sabit ve `impl` blokları
- derleme hataları ve düzeltilmeleri, uyarıların tekrar gösterilmesi
- ortadan kalkan generic kod örneğinden sonra kendiliğinden tam derleme
- `check` ve `test` komutları, incremental derleme açıkken ve kapalıyken

CI bunları her push'ta Linux, macOS ve Windows'ta, ayrıca Linux'ta desteklenen en eski sürümle (Rust 1.89) çalıştırır. Ardından `./demo.sh` koşar ve iki programın çıktısı farklıysa hata verir.

### Gerçek projelerde

Bu betikler projeyi `target/bench/` altına indirir ve iki aracı karşılaştırır. Linux gerekir, rust-analyzer için ayrıca Rust 1.101. Ölçüm sırasında makinede başka iş çalıştırmayın.

```bash
bench/ripgrep.sh
```

```bash
bench/rust-analyzer.sh edits
```

```bash
bench/rust-analyzer.sh commits
```

| Betik | Ne yapar | Süre | Son sonuç |
|---|---|---|---|
| `ripgrep.sh` | 40 gerçek commit'te çıktıları karşılaştırır, ripgrep'in kendi testlerini çalıştırır | ~4 dk | 40/40 aynı, 1389 test geçti |
| `rust-analyzer.sh edits` | 5 düzenlemeyi üçer kez ölçer | ~10 dk | 15/15 aynı, %48-87 kazanç |
| `rust-analyzer.sh commits` | 16 ardışık commit'i ölçer | ~20 dk | 16/16 aynı, toplamda %7 kazanç |

Ham çıktılar [`bench/results`](bench/results) klasöründedir.

## Lisans

[MIT](LICENSE-MIT) veya [Apache-2.0](LICENSE-APACHE), tercihinize göre.
