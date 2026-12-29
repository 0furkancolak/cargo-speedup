<div align="center">

<img src="assets/logo/logo.svg" width="112" alt="">

<h1>Cargo Speedup</h1>

Çok crate'li Rust projelerinde yeniden derlemeyi kısaltır. Bir düzenleme öbür crate'leri etkileyemiyorsa onlar yeniden derlenmez.

[Web sitesi](https://cargo-speedup.nafru.com/) | [İndirme](https://github.com/0furkancolak/cargo-speedup/releases/latest) | [Destek](https://github.com/sponsors/nafrucom)

[English](README.md) | Türkçe | [Deutsch](README.de.md)

[![Sürüm](https://img.shields.io/github/v/release/0furkancolak/cargo-speedup)](https://github.com/0furkancolak/cargo-speedup/releases/latest)
[![CI](https://github.com/0furkancolak/cargo-speedup/actions/workflows/ci.yml/badge.svg)](https://github.com/0furkancolak/cargo-speedup/actions/workflows/ci.yml)
[![Lisans](https://img.shields.io/badge/Lisans-Apache--2.0-blue)](LICENSE)

</div>

![cargo speedup build --explain düzenlenen crate'i derliyor, programı oluşturuyor ve beş crate'i nedeniyle birlikte atlıyor](docs/ekran.png)

> [!IMPORTANT]
> Yayın derlemelerinde ve CI'da normal `cargo build` kullanılması gerekir.

## Neden

Bir fonksiyonun içinde tek satır değiştiriyorsunuz. Cargo ona bağlı bütün crate'leri yeniden derliyor, oysa çoğu o fonksiyonun yalnızca imzasını görüyor. Çok crate'li bir projede sonucu değiştirmeyen bir iş için bekliyorsunuz.

Cargo Speedup kaynağın eski ve yeni halini karşılaştırır. Değişikliği başka bir crate göremiyorsa düzenlenen crate'i derler, programı linkler ve gerisine dokunmaz. Ayrıca derleme ayarlarını kendi projenizde ölçüp işe yarayanları önerebilir.

## Özellikler

- **Aynı komutlar.** `build`, `check`, `run` ve `test` için `cargo` yerine `cargo speedup` yazılır. Kararlı Rust yeterlidir.
- **Nedenini söyler.** `--explain` neyin derlendiğini, neyin atlandığını ve her birinin nedenini yazar.
- **Şüphede tam derler.** Karar veremediği her şeyi görünür sayar ve bağlı crate'leri de derler.
- **Ayarları ölçer.** `cargo speedup` debug bilgisi ve linker gibi ayarları projenizin bir kopyasında dener.
- **Şansa bakmaz.** En iyi birleşim ikinci kez ölçülür. Kazanç tekrarlanmazsa hiçbir şey önerilmez.
- **Başka bir makine derleyebilir.** `--remote` ile SSH üzerinden ulaştığınız bir sunucu derler, makineniz programı linkler ve çalıştırır.
- **Dosyalarınız olduğu gibi kalır.** Ayarlar yalnızca `cargo speedup apply` komutuyla yazılır.

## Sonuçlar

rust-analyzer, 4 çekirdekli Linux, Rust 1.101, `cargo build --bin rust-analyzer`, 3 tekrarın medyanı:

| Düzenleme | `cargo build` | `cargo speedup build` | Kazanç |
| --- | --- | --- | --- |
| `syntax`: fonksiyon gövdesi | 18,1 sn | 3,1 sn | %83 |
| `syntax`: yeni private fonksiyon | 17,2 sn | 2,8 sn | %84 |
| `base-db`: fonksiyon gövdesi | 15,7 sn | 2,1 sn | %87 |
| `hir-ty`, en büyük crate: fonksiyon gövdesi | 12,9 sn | 6,8 sn | %48 |

**Her değişiklikte kazandırmaz.** Art arda 16 gerçek commit'te toplam süre 436 saniyeden 407 saniyeye indi, yani %7. Çünkü çoğu ortak bir arayüzü gerçekten değiştiriyor. Fark, küçük düzenle, derle ve dene adımlarında görülür. Tek crate'li projede kazanç beklenmez. Ham sonuçlar [bench/results](bench/results) klasöründedir.

## Kurulum

`cargo` ile birlikte Rust gerekir. Kurulumdan sonra `cargo speedup` her projede çalışır.

**macOS ve Linux**, [Homebrew](https://brew.sh) ile:

```sh
brew install 0furkancolak/tap/cargo-speedup
```

**Windows**, [Scoop](https://scoop.sh) ile:

```powershell
scoop bucket add 0furkancolak https://github.com/0furkancolak/scoop-bucket
scoop install cargo-speedup
```

**Kurulum dosyaları ve arşivler** [son sürümün sayfasındadır](https://github.com/0furkancolak/cargo-speedup/releases/latest):

| Sistem | Dosya |
| --- | --- |
| Windows (x86_64) | `-setup.exe`, yalnızca sizin kullanıcınız için kurar ve programı `PATH` değerine ekler |
| Debian ve Ubuntu (x86_64) | `.deb` |
| Diğer Linux sistemleri (x86_64) | `.tar.gz` |

Mac paketi imzalı ve Apple onaylıdır. Windows dosyaları imzasızdır, elle indirdiğiniz dosyayı ilk açışınızda Windows uyarır. İndirdiğiniz dosyanın bozulmadığını aynı sayfadaki `SHA256SUMS` ile denetleyebilirsiniz.

**Kaynaktan** kurmak için Rust 1.89 veya üstü gerekir:

```sh
git clone https://github.com/0furkancolak/cargo-speedup
cd cargo-speedup
cargo install --locked --path .
```

## Hızlı başlangıç

```sh
cargo speedup build             # derler, değişikliği göremeyen crate'leri atlar
cargo speedup build --explain   # neyin neden atlandığını da gösterir
cargo speedup test              # testler için aynısı
cargo speedup                   # derleme ayarlarını ölçer, birkaç dakika sürer
cargo speedup apply             # ölçülen ayarları projenize yazar
```

Kendi projeniz olmadan görmek isterseniz bu reponun bir kopyasında `./demo.sh` çalıştırabilirsiniz. Küçük bir proje oluşturur, iki komutla dörder kez derler ve programları karşılaştırır.

## Başka bir makinede derlemek

```sh
cargo speedup run --remote myserver   # ~/.ssh/config dosyasındaki bir ad
```

Sunucu derler, makineniz programı linkler ve çalıştırır. Linux ve macOS makineleri arasında `build`, `check`, `run` ve `test` için çalışır. `--run-there` ile programlar ve testler de sunucuda çalışır.

Derleme yükünü makinenizden alır. Yalnızca sunucu makinenizden belirgin biçimde hızlıysa ya da makineniz meşgulse daha hızlıdır. ripgrep, Apple M4 ve 8 iş parçacıklı eski bir sunucuyla tek başına Mac daha hızlıydı: ilk derleme 33,2 yerine 10,0 saniye, düzenleme sonrası derleme 3,4 yerine yaklaşık 1 saniye sürdü.

Sunucuda anahtarla SSH erişimi, `rsync`, bir C derleyicisi, aynı Rust sürümü ve cargo-speedup'ın aynı sürümü gerekir. Araç oraya hiçbir şey kurmaz. Bir şey eksikse nasıl kurulacağını yazar. Proje bir Git reposunda olmalıdır.

> [!WARNING]
> Sunucu build script'lerinizi ve proc macro'larınızı çalıştırır, geri gönderdikleri de makinenizde çalışır. Yalnızca kendi makineniz kadar güvendiğiniz bir sunucu kullanılmalıdır.

Seçenekler, Tailscale, WireGuard ve Cloudflare Tunnel örnekleri ve bütün ölçümler [kullanım kılavuzundadır](docs/usage.tr.md#başka-bir-makinede-derlemek).

## Sınırlar

- Yayın derlemelerinde ve CI'da normal `cargo build` kullanılması gerekir.
- Fonksiyon gövdesindeki bir makro çağrısı, öbür crate'lerin gördüğü bir `impl` üretebilir. Bu, çağrının kendisinden anlaşılmıyorsa değişiklik gözden kaçabilir. Bir şey tuhaf görünürse `cargo build` ile karşılaştırabilirsiniz.
- Atlanan crate'lerdeki generic ve inline kodun panic satır numaraları ile debug bilgisi, bir sonraki tam derlemeye kadar eski kalabilir.
- Yalnızca `opt-level = 0` crate'lerde tam çalışır, workspace dışındaki bağımlılıklara dokunmaz.
- Düzenlenen crate'i bir proc macro kullanıyorsa, o makroyu kullanan crate'ler yeniden derlenebilir. macOS ve Windows'ta bu hep olur.
- `RUSTC_WORKSPACE_WRAPPER` ile birlikte kullanılamaz. Normal `cargo build` ile dönüşümlü kullanınca workspace crate'leri iki kez derlenir.
- Uzak derleme yalnızca kararlı Rust ve dev profiliyle çalışır. Git'in yok saydığı dosyalar gönderilmez, Git alt modülleri desteklenmez. Doc testleri yalnızca `--run-there` ile çalışır. Linux sunucu Mac için derliyorsa C kodu içeren crate'ler orada Zig ister. Platformu farklı bir sunucuda Linux programı derlenirken bunlar orada bir çapraz C derleyicisi ister. Ortam değişkenleri sunucuya aktarılmaz. Ayrıntılar [uzak derlemenin sınırlarındadır](docs/usage.tr.md#uzak-derlemenin-sınırları).
- [Sonuçlar](#sonuçlar) bölümündeki süreler Linux'tandır.

Ayrıntılar [tam listededir](docs/usage.tr.md#atlamanın-sınırları). Ölçmenin de [kendi sınırları](docs/usage.tr.md#ölçmenin-sınırları) vardır.

## Belgeler

- [Kullanım kılavuzu](docs/usage.tr.md): nasıl karar verdiği, başka bir makinede derlemek, bütün seçenekler ve ayarlar, nasıl ölçtüğü, testler ve karşılaştırmalar.
- [Değişiklikler](CHANGELOG.md) (İngilizce)
- [Güvenlik](SECURITY.md) (İngilizce)

## Katkı

Hataları ve önerilerinizi [issue](https://github.com/0furkancolak/cargo-speedup/issues) olarak yazabilirsiniz. En yararlı bildirim, `cargo build` ile farklı sonuç veren bir derlemedir. Değişiklik göndermeden önce `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings` ve `cargo test --locked` komutlarının temiz geçmesi beklenir. Güvenlik sorunları herkese açık bir issue olarak yazılmamalıdır, nasıl özel olarak bildirileceği [SECURITY.md](SECURITY.md) dosyasındadır.

## Destek

Cargo Speedup ücretsizdir. İşinize yarıyorsa [GitHub Sponsors](https://github.com/sponsors/nafrucom) üzerinden destek olabilirsiniz, olmasanız da bütün özellikler ücretsiz kalır.

## Lisans

[Apache-2.0](LICENSE). Programın içindeki kütüphanelerin lisansları [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt) dosyasındadır.

Geliştiren: [Nafru](https://nafru.com). Diğer konular için [iletişim sayfasını](https://nafru.com/tr/iletisim) kullanabilirsiniz.
