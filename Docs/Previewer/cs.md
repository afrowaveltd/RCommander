# Prohlížeč (F3)

`F3` otevře soubor pod kurzorem ve vestavěném prohlížeči. Prohlížeč rozpozná, co
soubor *je*, podle prvních bajtů, nejen podle přípony, a zvolí nejlepší
zobrazení:

| Obsah | Jak se zobrazí |
| --- | --- |
| obrázky (PNG, JPEG, GIF, BMP, WebP) | dekóduje se a zmenší do okna |
| text (libovolné kódování) | dekóduje se s automatickou detekcí kódování, ohled na RTL |
| Markdown | vykreslený společným rendererem chatu a nápovědy; Zdroj ukáže původní text |
| CSV / TSV | číslované záznamy v tabulce, bez předpokládané hlavičky |
| JSON / TOML | rozbalovací strom normalizovaných hodnot |
| XML | rozbalovací strom elementů, atributů a textu; DTD a vlastní entity nejsou podporovány |
| HTML / SVG | zdroj nebo struktura XML; vizuální vykreslení zatím není k dispozici |
| DOCX/ODT, XLSX/ODS, PPTX/ODP | získaný text po oddílech, pojmenovaných rozsazích buněk nebo snímcích |
| archivy, spustitelné soubory, databáze, média | popis ve stavovém řádku, data dostupná v hexu |
| cokoli neznámého či binárního | integrovaný hexdump |

## Režimy

Na liště zvolte **Náhled**, **Zdroj**, **Hex** nebo **Obrázek**. Markdown se parsuje jednou a rozsáhlé dokumenty mají označený omezený náhled. Odkazy zobrazí svůj cíl bez jeho otevření. F4 upravuje původní zdroj se zvýrazněním syntaxe.

### Hexdump

Dump ukazuje offset, bajty ve skupinách a sloupec tisknutelných ASCII znaků — a je
určený ke *čtení*, nejen k podívání:

- **šířku si určujete sami**: posuvník *bajtů/řádek* dump okamžitě přeformátuje, od
  1 do 64 bajtů na řádek, bez znovunačtení souboru;
- **skroluje pořádně** oběma směry a kreslí jen viditelné řádky, takže
  několika-megabajtový soubor není pomalejší než malý;
- **kliknutím vyberete řádek**: pruh dole ukáže offset v hexu i desítkově a bajty
  daného řádku jako unsigned, signed, 16bitové a 32bitové číslo (little endian, jak to
  x86 formáty souborů myslí), plus ASCII;
- **přejít na** bere `0x200`, `512`, `200h` i holý hex a skočí tam — tak se sleduje
  hlavička, která říká „tabulka začíná na 0x200“.

Soubor, který není text, se otevře rovnou tady: není co dekódovat a předstírat opak
by ukázalo mojibake.

## Klávesy

| Klávesa | Akce |
| --- | --- |
| `F3` / `Enter` | otevře další soubor |
| `F2` | znovu načte soubor |
| `T`, `H`, `I`, `A` | přepne režim |
| `F7`, `Ctrl+F` | hledat text |
| `F3`, `Shift+F7` | hledat další |
| `+`, `-` | zvětšit / zmenšit |
| `Ctrl+0` | obnovit měřítko |
| `F` | přizpůsobit obrázek oknu |
| `W` | zapnout/vypnout zalamování řádků |
| `Esc`, `Alt+F4` | zavřít okno |

## Velké soubory

Pro náhled textu a hexu se načítá jen omezené množství dat (výchozí 8 MiB).
Stavový řádek upozorní, je-li náhled zkrácen, a vždy ukazuje přesnou velikost
souboru. Obrázky se dekódují s limitem pixelů, takže obrázek o 200 megapixelech
nemůže vyčerpat paměť — místo toho se pro zobrazení zmenší.

## Orientace

Je-li text arabský, hebrejský, perský nebo urdský, přepne se prohlížeč
automaticky na tok zprava doleva. Zarovnání lze ručně přepnout pomocí
`Ctrl+Right Shift` a `Ctrl+Left Shift`.


## Umístění v pracovním prostoru

Výchozí zobrazení překryje oba panely. Ovládací prvky umožňují přesun do
levého či pravého panelu nebo do plovoucího okna uvnitř hlavní aplikace.
Přesun nemění otevřený soubor ani rozepsaný text. Druhý panel zůstává
použitelný; kliknutím jej aktivujete. Samostatné okno operačního systému
ani integrovaný terminál zatím nejsou součástí této změny.

## Text dokumentů Office a OpenDocument

Režimy F3 **Náhled** a **Zdroj** zobrazují stejný text jako analýza dokumentu.
Volbami **Předchozí** a **Další** přecházíte mezi oddíly, pojmenovanými rozsahy
buněk nebo snímky. Text lze označit a zapnout jeho zalamování. Volba
**Obnovit** načte současnou verzi souboru. **Hex** zobrazí bajty kontejneru.
Čtení probíhá místně pomocí vestavěné čtečky. Náhled zobrazuje text a jeho
umístění v dokumentu. Rozvržení stránek, vložené objekty a animace vyžadují
vlastní prohlížeč.

## Náhled PDF (volitelný systémový renderer)

F3 v režimu Náhled vykresluje skutečné stránky místních PDF, pokud jsou
v PATH dostupné nástroje `pdfinfo` a `pdftoppm`. Na Debianu:
`sudo apt install poppler-utils`. Podporuje přechod mezi stránkami,
přiblížení a přizpůsobení oknu. Hex zůstává dostupný. Poppler není přibalen
ani přilinkován. Externí proces má časový limit a lze jej zrušit zavřením
prohlížeče. V náhledu PDF zvolte **Text** pro čtení a výběr textu stránky
pomocí nástroje `pdftotext`. Na Linuxu a Windows s architekturou x86-64 se u
strany bez textové vrstvy zobrazí **Možnosti OCR**. Tlačítko **Otevřít
oficiální stránku vydání** vede na ověřenou stránku ke stažení PdfCraftu.
Volba **Teď ne** nabídku zavře. Pro rozpoznání textu otevřete kopii PDF
v PdfCraftu a použijte nabídku Scan & OCR.
[Dokumentace k PdfCraftu v0.23.2](https://github.com/storytold/pdfcraft/blob/v0.23.2/README.md)

PdfCraft v0.23.2 pro Linux na x86-64 vyžaduje glibc 2.35 nebo novější.
Ve Windows můžete doporučený ZIP rozbalit do složky a aplikace ukládá
přenosné nastavení vedle svého spustitelného souboru.
[Balíčky pro Linux](https://github.com/storytold/pdfcraft/blob/v0.23.2/README.md#linux)
[Balíčky pro Windows](https://github.com/storytold/pdfcraft/blob/v0.23.2/README.md#windows)

Vzdálené PDF, zadávání hesel a rychlý náhled zůstávají otevřené.
