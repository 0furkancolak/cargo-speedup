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

### Sonuçlar

rust-analyzer (37 crate), 4 çekirdekli Linux, Rust 1.101. Medyan, 2-3 tekrar:

| Düzenleme | `cargo build` | `cargo speedup build` |
|---|---|---|
| `syntax`: fonksiyon gövdesi | 18,0 sn | 3,7 sn |
| `syntax`: yeni private fonksiyon | 19,0 sn | 3,2 sn |
| `base-db`: fonksiyon gövdesi | 17,4 sn | 2,4 sn |
| `ide-db`: fonksiyon gövdesi | 8,7 sn | 3,8 sn |

**Her değişiklikte kazandırmaz.** Gerçek commit'ler bütün olarak derlendiğinde (rust-analyzer'da 6, ripgrep'te 15 commit) toplam süre %4-6 *uzadı*, çünkü commit'lerin çoğu en az bir ortak arayüzü değiştiriyor. Kazanç, küçük düzenle-derle-dene adımlarındadır. Tek crate'li projelerde fayda beklemeyin.

### Nasıl çalışır?

Cargo, bir crate değişince ona bağlı bütün crate'leri yeniden derler. Oysa bağlı crate'ler çoğu fonksiyonun yalnızca imzasını görür. Araç kaynak kodu ayrıştırır. Değişiklik dışarıdan görünmüyorsa o crate'i derler ama eski metadata'sını korur, bağlı crate'leri atlar ve programı yeniden linkler.

Şunlar değişirse normal derleme yapılır: imzalar, tipler, `pub` öğeler, `use` satırları, generic / `const` / `async` / `#[inline]` fonksiyonlar, `-> impl Trait`, trait'lerin varsayılan metotları, makrolar, tanınmayan attribute'lar.

### Bilinmesi gerekenler

- Prototiptir. Yayın derlemelerinde ve CI'da normal `cargo build` kullanın.
- Atlanan crate'lerdeki generic ve inline kodun debug bilgisi ve panic satır numaraları, bir sonraki tam derlemeye kadar eski kalabilir.
- Nadiren, bağlı bir crate'in kullandığı generic kod örneği ortadan kalkar. Linker bunu fark eder ve araç kendiliğinden tam derleme yapar, o derleme normalden uzun sürer.
- Gövdesindeki bir makro çağrısı dışarıyı etkileyen bir `impl` üretiyorsa ve bu, çağrının kendisinden anlaşılmıyorsa değişiklik gözden kaçabilir. Şüphede `cargo build` ile karşılaştırın.
- Linux, macOS ve Windows'ta çalışır, testler üçünde de koşar. Yukarıdaki süreler Linux'tandır. macOS ve Windows'ta yalnızca ripgrep ile denendi: çıktılar aynıydı, kazanç küçüktü (proje zaten 1-3 saniyede derleniyor).
- Düzenlenen crate'i kullanan bir proc macro varsa, o makroyu kullanan crate'ler de yeniden derlenebilir. macOS ve Windows'ta bu hep olur, çünkü linker her dosyaya yeni bir kimlik yazar.
- Yalnızca `opt-level = 0` crate'lerde tam çalışır. Workspace üyesi olmayan bağımlılıklara dokunmaz.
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

## Lisans

[MIT](LICENSE-MIT) veya [Apache-2.0](LICENSE-APACHE), tercihinize göre.
