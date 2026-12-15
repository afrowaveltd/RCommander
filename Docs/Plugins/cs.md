# Pluginy

Plugin udělá z programu panel, aniž by se cokoli kompilovalo. Celý plugin je jeden soubor TOML
jménem `plugin.toml` a panel, který se objeví, je stejná dvojice panelů, kterou už znáte: levá a
pravá polovina okna s vlastními sloupci, vlastními řádky a vlastními klávesami.

## Kde plugin bydlí

| Adresář | K čemu |
| --- | --- |
| `<config>/plugins/<id>/plugin.toml` | co jste nainstalovali *vy*. Vyhrává nad přibaleným pluginem se stejným id |
| `plugins/` vedle aplikace | příklady, které se dodávají s RCommanderem |

`<config>` je váš uživatelský konfigurační adresář — na Linuxu `~/.config/rcommander`, na Windows
`%APPDATA%\rcommander`. Složka, jejíž `plugin.toml` nejde přečíst, se ohlásí ve stavovém řádku a
přeskočí; nikdy nezabrání startu aplikace.

**Jméno složky se musí rovnat id**, protože id je schéma URL: na `notes://` odpovídá
`plugins/notes/`. Znovu načíst adresář je příkaz `cm_ReloadPlugins`, takže nový plugin nepotřebuje
restart.

## Nejmenší fungující plugin

```toml
[plugin]
id = "notes"                    # malá písmena, musí se rovnat jménu složky
name = "Notes"
version = "1.0"
description = "Každá poznámka v Markdownu jako řádek panelu"

[source]
name = "Notes"                  # popisek v řádku cesty
list = ["./list.sh"]            # vypíše JSON pole objektů
open = ["./open.sh", "{path}"]  # nepovinné; {path} je klíč řádku
key = "path"                    # které pole JSONu řádek identifikuje

[[source.columns]]
id = "title"                    # první sloupec je název řádku
label = "Poznámka"
field = "title"
width = 300

[[source.columns]]
id = "words"
label = "Slova"
field = "words"
numeric = true

[source.capabilities]
allow = ["view"]                # seznam, který si můžete přečíst, a nic víc
```

Celá spustitelná verze je v `plugins/examples/notes/` — zkopírujte tu složku do
`<config>/plugins/notes` a otevřete `notes://`.

## Co musí vypisovací příkaz vypsat

JSON pole objektů, jeden objekt na řádek:

```json
[
  {"path": "/home/já/Poznámky/ahoj.md", "title": "ahoj", "words": 10},
  {"path": "/home/já/Poznámky/todo.md", "title": "todo", "words": 3}
]
```

Cokoli jiného je chyba, která řekne, co přišlo — prázdný panel nikdy nenahrazuje rozbitý příkaz,
protože „nástroj neodpověděl" a „tady nic není" nesmí vypadat stejně.

## Argumenty a proč tam není shell

`list` a `open` jsou pevná pole. V celém manifestu je právě jedna substituce: `{path}` v `open`
dostane klíč řádku. Hodnota se předává jako **jeden argument**, takže poznámka jménem `; rm -rf ~`
je název a ne instrukce. Kdo chce shell, musí ho jmenovat sám (`["sh", "-c", "…"]`) — a pak je to
jeho shell a jeho pravidla.

Příkazy se spouštějí ve složce pluginu, což je to, co dovolí nést si vlastní pomocný skript
(`./list.sh`) místo spoléhání na něco nainstalovaného v systému.

## Sloupce

- `id` — stabilní uvnitř pluginu a nikdy takové, které panel už používá (`name`, `ext`, `size`,
  `date`, `attrs`, `comment`, `mode`, `link`). Použití takového id se odmítne podle jména.
- `label` — text hlavičky.
- `field` — pole JSONu, které buňku naplní. Výchozí je `id`.
- `width` — preferovaná šířka v bodech. První sloupec vždy vyplní zbytek panelu.
- `numeric` — zarovnat vpravo, pro čísla.

Hlavičky sloupců pluginového zdroje nejsou tlačítka pro řazení: panel neumí porovnat dvě poznámky
tak, jako porovná dva názvy souborů.

## Schopnosti

`allow` vypisuje souborové operace, které v tomto místě existují: `copy`, `move`, `create`,
`delete`, `rename`, `view`. **Výchozí stav je nic** a právě v tom je celý smysl: plugin, který
nedeklaruje `delete`, nemůže mít smazané řádky. Klávesa se vykreslí jako nedostupná, příkaz se
odmítne dřív, než se cokoli zařadí, a neobjeví se žádný schvalovací dialog — protože není co
schvalovat.

Ani deklarovaná schopnost není oprávnění. Pluginový zdroj je *místo*, a i tam, kde mazání
deklaruje, rozhoduje politika, schvalovací dialog a audit stejně jako u místního souboru.

## Zásluhy

Když plugin staví na práci někoho jiného — knihovně, kterou volá, službě, na kterou sahá, nástroji,
který řídí — napište to a stránka pluginů to pod pluginem ukáže s odkazem, který si člověk může
ověřit:

```toml
[[plugin.credits]]
name = "quick-xml"                                  # nástroj, jak mu říká jeho vlastní projekt
author = "Johann Tuffe"                             # kdo ho vytvořil
url = "https://github.com/tafia/quick-xml"          # oficiální stránka
license = "MIT"                                     # volitelné: licence, jak ji uvádí projekt
provenance = "https://github.com/tafia/quick-xml/tree/v0.41.0"  # volitelné: přesný zdroj
```

Přijme se až osm zásluh, každá se jménem a autorem do 120 znaků a s oficiálním odkazem `https://`
(nebo `http://`) s hostitelem do 400 znaků. Odkaz, který není webová stránka — `file:`,
`javascript:`, cokoli bez hostitele — odmítne celý manifest se zprávou, která zásluhu pojmenuje:
uvedení, které nikdo nemůže sledovat, je horší než žádné. Nic se nestahuje: zásluha je popisek
a odkaz, nikdy požadavek.

`license` a `provenance` jsou volitelné a zobrazí se vedle zásluhy, když je uvedete. `license` je
krátký popisek nejvýše 64 tisknutelných znaků (vejde se i výraz SPDX jako `Apache-2.0 OR MIT`);
`provenance` je druhý webový odkaz stejného tvaru a limitu jako oficiální stránka, který míří na
přesný zdroj nebo revizi, ze které plugin vychází. Chybná hodnota se odmítne, nikdy se tiše nezahodí,
a aplikace ji nevykládá: licence se neporovnává s žádnou politikou a uvedená zásluha nikdy
nenahrazuje licenční a NOTICE soubory upstreamu.

Tak zůstává práce třetích stran vidět, aniž by si to musel někdo pamatovat — licenční a provenienční
poznámky, které se dodávají vedle kódu, najdete v `Docs/ThirdParty/`.

## Druhá backendová vrstva: nástroj místo programu

Všechno výš popisuje program, který vypíše řádky. Stejný manifest může místo toho jmenovat **nástroj
na MCP serveru**, který už máte nastavený v panelu MCP agenta, a nic dalšího se nemění: sloupce,
brána schopností, lišta funkčních kláves i panel jsou stejný kód.

```toml
[plugin]
id = "mail"
name = "MailCraft"

[source]
name = "Pošta"
backend = "mcp"                 # program je pořád výchozí
server = "mailcraft"            # jméno, pod kterým je v panelu MCP agenta
list = ["list_messages"]        # jedno jméno nástroje, žádné argumenty
open = ["read_message"]
key = "id"

[source.list_arguments]         # pevné argumenty každého výpisu
folder = "inbox"

[source.open_arguments]         # {path} dostane klíč řádku
id = "{path}"

[[source.columns]]
id = "subject"
label = "Předmět"
field = "subject"

[source.capabilities]
allow = ["view"]
```

Nástroj musí vrátit stejný tvar, jaký vypíše program: JSON pole objektů. Server, který pošle
`structuredContent`, se čte odtamtud; server, který pošle text, se parsuje jako JSON. `isError: true`
ze serveru se stane chybou panelu, doslova.

Dvě poctivá omezení téhle vrstvy, obě vynucená, ne jen popsaná:

- **Nezapisuje.** Deklarovat `copy`, `move`, `create`, `delete` nebo `rename` se odmítne už při
  načtení manifestu, protože adaptér je nemá jak provést — manifest nesmí slibovat, co kód neumí.
- **Připojuje se pro každé volání.** Obnovení otevře spojení a zavře ho, takže výpis nikdy nedrží
  potomka otevřeného pro panel, na který se nikdo nedívá. Cenou je jedno handshake na obnovení.

Manifest, který jmenuje server, jenž nikdo nenastavil, se jednou ohlásí při načtení — *needs the MCP
server „mailcraft", which is not configured* — a přeskočí, místo aby se stal panelem, který selhává
při každém stisku klávesy.

## Co zatím nejde

- **Akce řádku** (položka *Odpovědět* nebo *Exportovat* v místní nabídce) umí zdroje kompilované
  do aplikace, ale manifest je zatím neumí deklarovat.
- **Zápis** přes MCP backend; deklarované akce řádku; řazení uvnitř zdroje.
- **Zápis**: manifestový zdroj neumí vytvářet, přesouvat ani mazat; `allow` jen říká, co by mělo
  smysl, kdyby mohl.

## Lokalizace pluginů

Plugin může obsahovat vlastní slovníky v `plugins/<id>/locales/`, ve
stejném formátu TOML jako hlavní aplikace. Například
`plugins/notes/locales/cs.toml`:

```toml
[meta]
code = "cs"
name = "Czech"
native_name = "Čeština"
direction = "ltr"
version = 1

[strings]
"plugin.name" = "Poznámky"
"plugin.description" = "Správa poznámek"
"source.name" = "Moje poznámky"
"column.title.label" = "Název"
"column.words.label" = "Počet slov"
```

Slovníky se načítají automaticky při načtení pluginu. Pro každý klíč
se zkouší aktuální jazyk, jeho základní varianta, angličtina a nakonec
původní popisek z manifestu. Každý plugin má vlastní překladový prostor,
takže nepřepisuje hlavní slovník ani jiný plugin. Automaticky se překládají
názvy, popis a hlavičky sloupců; další klíče jsou dostupné přes
`Model::plugin_t` a `Model::plugin_tf`. Identifikátory, příkazy a oprávnění
se nemění. Chybný slovník nezablokuje platný plugin. Po změně jazyka
použijte Znovu načíst pluginy. Směr rozhraní určuje hlavní aplikace.

