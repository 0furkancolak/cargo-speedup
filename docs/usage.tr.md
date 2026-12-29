# Cargo Speedup kullanım kılavuzu

Kısa tanıtım ve kurulum [README](../README.tr.md) sayfasındadır.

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

### Atlamanın sınırları

- Yayın derlemelerinde ve CI'da normal `cargo build` kullanılması gerekir.
- Atlanan crate'lerdeki generic ve inline kodun debug bilgisi ve panic satır numaraları, bir sonraki tam derlemeye kadar eski kalabilir.
- Nadiren, bağlı bir crate'in kullandığı generic kod örneği ortadan kalkar. Linker bunu fark eder ve araç kendiliğinden tam derleme yapar, o derleme normalden uzun sürer.
- Gövdesindeki bir makro çağrısı dışarıyı etkileyen bir `impl` üretiyorsa ve bu, çağrının kendisinden anlaşılmıyorsa değişiklik gözden kaçabilir. Şüphede `cargo build` ile karşılaştırın.
- Linux, macOS ve Windows'ta çalışır. Yukarıdaki süreler Linux'tandır.
- Düzenlenen crate'i kullanan bir proc macro varsa, o makroyu kullanan crate'ler de yeniden derlenebilir. macOS ve Windows'ta bu hep olur, çünkü linker her dosyaya yeni bir kimlik yazar.
- Yalnızca `opt-level = 0` crate'lerde tam çalışır. Workspace üyesi olmayan bağımlılıklara dokunmaz.
- Private bir `use` ile gelen trait, adı da geçiyorsa, görünür generic bir gövdedeki metot çağrısının anlamını kuramsal olarak değiştirebilir. Araç bunu fark etmez.
- `RUSTC_WORKSPACE_WRAPPER` ile birlikte kullanılamaz. Normal `cargo build` ile dönüşümlü kullanınca workspace crate'leri iki kez derlenir.

## Başka bir makinede derlemek

Başka bir makine derler, bu makine linkler ve çalıştırır. Öbür makineye burada sunucu denir:

```bash
cargo speedup run --remote myserver
```

`myserver`, `~/.ssh/config` dosyanızdaki bir addır. `build`, `check`, `run` ve `test` çalışır. Düzenlemenin etkileyemeyeceği crate'ler sunucuda da atlanır, `--explain` bunları gösterir.

Derleme yükünü makinenizden alır. Yalnızca sunucu makinenizden belirgin biçimde hızlıysa ya da makineniz meşgulse daha hızlıdır. [Ölçümlerde](#uzak-derlemenin-sonuçları) yerel derlemenin daha hızlı olduğu bir örnek görülebilir.

```mermaid
flowchart TD
    A[Değişen dosyalar sunucuya gider] --> B[Sunucu derler]
    B --> C{Hangi seçenek?}
    C -- "--link here" --> D[Bu makine derlenen kodu alır ve linkler]
    C -- "--link there" --> E[Sunucu linkler, bu makine programı alır]
    C -- "--run-there" --> F[Sunucu linkler ve çalıştırır]
    D --> G[Programlar ve testler bu makinede çalışır]
    E --> G
```

| Seçenek | Anlamı | Varsayılan |
|---|---|---|
| `--remote <host>` | Bu sunucuda derler. Arkası boş bırakılan `--remote=` yerelde derler | Ayarlıysa `CARGO_SPEEDUP_REMOTE` değişkeni |
| `--link here` | Sunucu derler, bu makine kendi `cc`'siyle linkler | İki makinenin platformu farklıysa |
| `--link there` | Linklemeyi de sunucu yapar, bitmiş program alınır | İki makinenin platformu aynıysa |
| `--run-there` | `run` ve `test` için: programlar ve testler sunucu için derlenir ve orada çalışır. Hiçbir şey geri alınmaz. `--link` ile birlikte kullanılamaz | Kapalı |

Seçenekler `--` işaretinden önce yazılır. Bitmiş programlar `target/<platform>/debug/` klasöründedir, örneğin `target/aarch64-apple-darwin/debug/`.

### Gerekenler

İki makinede de Linux veya macOS çalışır, proje de bir Git reposundadır.

- **Sunucu:** anahtarla SSH erişimi, `rsync`, bir C derleyicisi (`cc`), cargo-speedup'ın aynı sürümü, aynı Rust sürümü ve makinenizin hedefi (`rustup target add`). `--run-there` ile hedef gerekmez.
- **Bu makine:** `ssh`, `rsync`, `git` ve linklemek için `cc`. Mac'te `cc`, Xcode komut satırı araçlarıyla gelir.

Araç sunucuya hiçbir şey kurmaz. Sunucuda bir şey eksikse durur ve nasıl kurulacağını yazar: Rust ile gelenler için komutu, `cc` ve `rsync` için Debian ve Ubuntu örneğini, Zig için indirme bağlantısını verir. Eski bir rustup sürümü, projenin adını verdiği toolchain'i kendiliğinden kurabilir.

### SSH

Araç `ssh` komutunu çağırır ve `~/.ssh/config` dosyanızı kullanır. Kendisi port veya tünel açmaz. Bağlantı derlemeden sonra 60 saniye açık kalır, böylece sonraki derleme daha hızlı başlar. `ssh myserver` soru sormadan bağlanıyorsa bağlantı hazırdır. Birkaç örnek:

```text
# Tailscale: makinenin tailnet'teki adı
Host myserver
    HostName buildbox
    User me

# WireGuard: makinenin tüneldeki adresi
Host myserver
    HostName 10.0.0.2
    User me

# Cloudflare Tunnel: bu makinede cloudflared gerekir
Host myserver
    HostName ssh.example.com
    User me
    ProxyCommand cloudflared access ssh --hostname %h
```

### Güven

Sunucu projenizin build script'lerini ve proc macro'larını çalıştırır, geri gönderdikleri de makinenizde linklenir ve çalışır. Yalnızca kendi makineniz kadar güvendiğiniz bir sunucu kullanılmalıdır.

### C kodu ve Zig

Linux sunucu Mac için derlerken, C kodu içeren crate'ler sunucuda [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild) ve [Zig](https://ziglang.org/download/) ister. C kodu olmayan projelerde ikisi de gerekmez. Zig, SSH üzerinden çalışan bir komutun gördüğü `PATH` içinde olmalıdır. Bu, çoğu zaman terminaldekinden kısadır. `~/.cargo/bin` her zaman aranır.

`--link there` de platformlar farklıysa, C kodu olsun olmasın, ikisini birden ister. Bu durumda yalnızca macOS programları için çalışır.

Platformu farklı bir sunucuda Linux programı derlenirken, C kodu içeren crate'ler sunucuda ayarlanmış bir çapraz C derleyicisi ister, örneğin `CC_<target>` ile. Bu, sunucu Mac olduğunda ve işlemcisi farklı bir Linux sunucuda geçerlidir. Programın kendisi makinenizde, onun kendi `cc`'siyle linklenir.

Framework'ler ve Apple'ın kendi kitaplıkları Apple'ın SDK'sını ister, o da yalnızca Mac'te vardır. Bunları kullanan programlar Mac'te linklenir, varsayılan da budur. SDK'daki başlık dosyalarını, örneğin bir framework'ünkileri kullanan C kodu Mac'te derlenmelidir.

### Neler gönderilir?

Git çalışma kopyasındaki dosyalar sunucuda `~/.cache/cargo-speedup/` altına gider. `.git`, target klasörü ve Git'in yok saydıkları gönderilmez. Git'in henüz tanımadığı yeni dosyalar da gönderilir. Sunucudaki klasör, derleme sürmüyorken istendiği zaman silinebilir. Sonraki derleme o zaman tam derleme olur.

- Git `Cargo.lock` dosyasını yok sayıyorsa dosya gönderilmez ve sunucu bağımlılık sürümlerini kendisi seçer. Araç bunu uyarı olarak yazar.
- Sunucudaki Cargo `Cargo.lock` dosyasını değiştirirse, örneğin yeni bir bağımlılık eklendiğinde, değişiklik orada kalır. `cargo update --workspace` makinenizdeki dosyayı günceller.
- Git'e soru soran bir build script yanıt alamaz. Örneğin ripgrep'in `--version` çıktısında commit yer almaz.
- Alt modüller ve çalışma kopyasının içindeki başka repolar bir mesajla reddedilir.
- Derlemenin istediği her şey çalışma kopyasında olmalıdır. Sunucu, crate'leri registry'den kendisi indirir.

### Uzak derlemenin sınırları

- Yalnızca kararlı Rust ve dev profili. `--release`, `--profile` ve `--target` gibi seçenekler reddedilir.
- Bu makinedeki `RUSTFLAGS`, `CARGO_ENCODED_RUSTFLAGS`, `CARGO_BUILD_RUSTFLAGS`, `CARGO_TARGET_*_RUSTFLAGS`, `CARGO_BUILD_TARGET` ve `CARGO_PROFILE_*` aktarılmaz, ayarlıysa araç uyarır.
- Araç öbür ortam değişkenlerini de aktarmaz ve bunlar için uyarmaz. Build script'ler ve `env!` bunları görmez, `--run-there` ile çalışan programlar ve testler de görmez: `RUST_LOG=debug cargo speedup run --run-there` etkisizdir. Bu makinede çalışan programlar ve testler değişkenleri her zamanki gibi alır.
- Bu makinede çalışan programlar ve testler, Cargo'nun kendisinin ayarlayacağı değişkenleri almaz: `.cargo/config.toml` içindeki `[env]` ve `CARGO_PKG_*`. `CARGO_MANIFEST_DIR` ayarlanır. Koddaki `env!` hepsinde çalışır.
- Çalışma kopyasının dışındaki Cargo ayarları (örneğin `~/.cargo/config.toml`) aktarılmaz.
- `env!("CARGO_MANIFEST_DIR")` ve `env!("CARGO_BIN_EXE_...")`, bitmiş programda sunucunun klasörlerini gösterir. Dosyaları bunlarla bulan testler `--run-there` ile çalışır.
- Doc testleri çalışmaz. Bir proc macro'nun testleri yalnızca iki makinenin platformu aynıysa çalışır. `--run-there` ile ikisi de çalışır.
- `--quiet` test programlarına ulaşmaz. `cargo speedup test -- --quiet` ulaşır.
- Projenin kendi derlediği paylaşımlı kitaplıklar için arama yolu ayarlanmaz.
- `--run-there` ile terminalde Ctrl-C, sunucudaki programı da durdurur. Girdi veya çıktı yönlendirilmişse program orada çalışmayı sürdürebilir.
- `--run-there` ile 255 koduyla çıkan bir program kopmuş bağlantı gibi görünür, çünkü `ssh` de aynı kodu kullanır. Mesaj iki olasılığı da yazar.
- Linux sunucuda rustc, Mac için derlerken `xcrun` komutunu bulamadığını yazabilir. Bu uyarı zararsızdır.
- [Atlamanın sınırları](#atlamanın-sınırları) burada da geçerlidir.

### Uzak derlemenin sonuçları

ripgrep 15.1.0, dev profili, Rust 1.101, 29 Aralık 2026'da birer kez ölçüldü. Mac'te Apple M4 var. Sunucuda 2,53 GHz hızında, 8 iş parçacıklı bir Intel Xeon X3440 var, sunucuya ev internetinden SSH ile bağlanıldı. Crate'ler önceden indirilmişti. Süreler, gönderme ve alma dahil bütün komutundur:

| | İlk derleme | `core` düzenlemesi | `globset` düzenlemesi | `grep-cli` düzenlemesi |
|---|---|---|---|---|
| Mac, `cargo build` | 13,4 sn | 0,8 sn | 1,3 sn | 1,0 sn |
| Mac, `cargo speedup build` | 10,0 sn | 0,8 sn | 0,9 sn | 1,1 sn |
| Uzak, Mac'te linklenen | 33,2 sn | 3,6 sn | 3,4 sn | 3,3 sn |
| Uzak, `--link there` | 24,6 sn | 5,6 sn | 4,5 sn | 4,1 sn |

**Burada tek başına Mac daha hızlıdır**, hem ilk derlemede hem her düzenlemeden sonra. Sunucunun kazandırdığı, Mac'in üzerinden kalkan derleme yüküdür.

Programlar beş aramada yerel derlemeyle aynı çıktıyı verdi, yalnızca `--version` içindeki commit farklıydı. Küçük bir projenin ve C kodu içeren `ring` kullanan bir projenin çıktısı da aynıydı.

## Ayarları denemek

Ayarları tek tek dener, ölçer ve yalnızca işe yarayanları önerir.

### Kullanım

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

### Ölçmenin sınırları

- Uzun sürer: her ayar projeyi sıfırdan derler. Ölçüm sırasında makinede başka ağır iş çalıştırmayın.
- Temiz derleme ayar başına bir kez ölçülür, bu yüzden küçük farkları kesin değildir.
- Yalnızca `dev` profili ve makinenin kendi hedefi desteklenir.
- Workspace dışındaki `path` bağımlılıkları desteklenmez.
- `sccache` gibi sarmalayıcılar ölçüm sırasında kapatılır.
- Linker ayarı `.cargo/config.toml` dosyasına yazılır. Bu dosya repoya giriyorsa ekipteki herkesin (ve CI'ın) o linker'ı kurması gerekir.

## Testler

```bash
cargo test
```

Bütün testleri çalıştırır ve bir iki dakika sürer. Ağ erişimi yalnızca bağımlılıklar indirilmemişse gerekir.

| Dosya | Test | Neyi doğrular |
|---|---|---|
| `src/*.rs` | 47 birim testi | Aşağıdaki tablo |
| `tests/build.rs` | 6 uçtan uca test | `cargo speedup build` ile derlenen programın `cargo build` ile aynı çıktıyı vermesi |
| `tests/end_to_end.rs` | 3 uçtan uca test | Ayar denemesinin proje dosyalarına dokunmaması, `apply`, geri alma |
| `tests/remote.rs` | 52 uçtan uca test | Uzak derlemenin yerel derlemeyle aynı programı üretmesi, sunucudaki eksiklerin bildirilmesi. Yalnızca Linux ve macOS'ta, 8'i yalnızca macOS'ta |

Birim testleri:

| Modül | Test | Konu |
|---|---|---|
| `interface` | 8 | Hangi değişikliği diğer crate'ler görebilir, hangisini göremez |
| `search` | 5 | Ölçüm gürültüsünün kazanç sayılmaması, ayarların birleştirilmesi |
| `settings` | 5 | `Cargo.toml` yazarken yorumların ve biçimin korunması |
| `rlib` | 2 | rustc'nin ürettiği kitaplıklarda metadata değiştirme |
| `build`, `cli` | 5 | Seçenekler ve `--explain` çıktısı |
| `wrapper`, `project` | 4 | Güvenli olmayan derleyici ayarlarında geri durma, gerektiğinde tam derlemeye dönme, düzenlenecek dosyanın seçimi, kabuk için tırnaklama |
| `remote`, `command_line` | 9 | Uzak derlemenin seçenekleri, Cargo komutunun okunması, hangi dosyaların gönderildiği |
| `capture` | 7 | Link adımının kaydedilmesi ve başka bir makinede yinelenmesi |
| `serve` | 2 | Sunucudaki Cargo komutu ve ayarları |

`tests/build.rs` küçük bir workspace'i (proc macro dahil) iki araçla da derler ve şunları dener:

- fonksiyon gövdesi, `Drop`, generic, `#[inline]`, `const fn`, tip ve `include_str!` değişiklikleri
- yeni private fonksiyon, tip, sabit ve `impl` blokları
- derleme hataları ve düzeltilmeleri, uyarıların tekrar gösterilmesi
- ortadan kalkan generic kod örneğinden sonra kendiliğinden tam derleme
- `check` ve `test` komutları, incremental derleme açıkken ve kapalıyken

`tests/remote.rs` sunucu istemez: küçük bir betik `ssh`'in yerine geçer ve komutları başka bir ev klasöründe çalıştırır. C kodlu testlerde başka bir betik `cargo-zigbuild`'in yerine geçer.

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

Ham çıktılar [`bench/results`](../bench/results) klasöründedir.
