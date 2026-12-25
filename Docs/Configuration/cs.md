# Konfigurace

*Konfigurace → Možnosti* upravuje hlavní nastavení. Změny se projevují živě a do
`settings.toml` se zapíší po potvrzení. Levý sloupec dialogu seskupuje stránky podle
účelu — **Vzhled**, **Soubory a nástroje**, **Síť a účty**, **Klíčenka a zabezpečení**,
**Agent a rozšíření**, **Systém** — a dole vždy ukazuje stav klíčenky; kliknutím se
otevře stránka *Klíčenka*.

| Sekce | Co ovládá |
| --- | --- |
| Zobrazení | režim zobrazení, skryté soubory, položku `..`, velikost písma, výšku řádku, ikony, náhledy, přirozené řazení |
| Jazyk | jazyk rozhraní, náhled směru |
| Barvy | světlý/tmavý motiv, barvy kurzoru a označení, barvy podle typu souboru |
| Písma | tři role textu — základní, nadpisy a nepoměrné — každá s vlastní rodinou a velikostí |
| Editor | vestavěný editor nebo externí příkaz, písmo, šířka tabulátoru, konce řádků, zalamování |
| Archivy | výchozí formát archivu, úroveň komprese, přípony archivů |
| Proxy | režim síťové proxy (systém, prostředí, ruční, přímé), ruční adresa a výjimky, tlačítko testu |
| FTP | pasivní režim, MLSD, kódování, časové limity, tlačítko správy uložených připojení a odkaz na klíčenku |
| GitHub | připojení GitHub jen pro čtení a jeho token, uložený výhradně v klíčence |
| Modely | připojení AI modelů, odchozí síť, vyhledávání a ukládání klíčů API do klíčenky |
| **Klíčenka** | stav klíčenky, tlačítka vytvoření/odemčení/zamčení, co chrání, a přímá tlačítka na účet Hugging Face, klíče API, připojení GitHub a nastavení FTP/SFTP |
| Zabezpečení | oprávnění agenta, které operace se vždy ptají, trvale povolené operace, tlačítko Zastavit všechno a auditní log; odkaz na stránku Klíčenka |
| Prompty | katalog promptů a editor |
| Pluginy | nainstalované pluginy, co smějí dělat a odkud jsou |
| MCP servery | MCP servery, jejich důvěra a co publikují |
| Agent | zapnutí MCP serveru, přenos, port, token, politika potvrzování, MCP klienti |
| Zkratky | celá klávesová mapa, upravitelná řádek po řádku |
| Nebezpečné | tovární nastavení |

## Co nabízí nabídka Konfigurace

Nabídka vypisuje stránky, které se staly samostatnými funkcemi, takže si nikdo
nemusí pamatovat, na které stránce je které nastavení:

| Položka | Otevře |
| --- | --- |
| *Možnosti* | dialog na první stránce |
| *Síťová proxy…*, *Připojení GitHub…*, *Modely a směrování…*, *MCP servery…*, *Klíčenka…*, *Zkratky…*, *Nastavení agenta…*, *Nastavení editoru…*, *Nastavení archivů…* | dialog přesně na dané stránce |
| *Barvy*, *Písma*, *Zabezpečení*, *Pluginy*, *Tovární nastavení…* | dialog na dané stránce |
| *Úložiště údajů…* | formulář úložiště pro `secrets.enc`: vytvoření hlavního hesla nebo odemčení existujícího úložiště |
| *Tmavé ↔ normální*, *Další téma* | přepne barevné téma |
| **Git →** | konfiguraci, Git panel, větve, remote, kopírování ven, stage, commit, klonování |
| **Síť →** | připojení a odpojení FTP/SFTP, stránky síťové proxy |
| **Agent →** | výběr modelu, okno chatu, *Chat v druhém panelu*, *Zobrazit soubory* (jen když panel daný pohled zobrazuje), *Modely a směrování…*, *MCP servery…* a panel MCP klienta |

Každý celopanelový pohled (chat, stav úloh, poskytovatelé, účtování a Knihovna
modelů) má stejnou horní lištu: **Soubory** pohled skryjí a vrátí výpis panelu,
**Přesunout** ho prohodí s druhým panelem a **Odpojit** otevře samostatné okno,
kde **Obnovit** pohled vrátí do volného panelu. Lišta tak vždy nabízí cestu zpět
ke dvěma souborovým panelům.

Zbytek je tam, kde se pracuje: souborové operace v *Soubory*, označování v
*Označit* a nástroje nad celým adresářem v *Příkazy*.

## Konfigurační soubor

`settings.toml` je určen i k ruční úpravě. Neznámé klíče se zachovají, takže se
soubor z novější verze stále načte. Soubor vznikne při prvním spuštění a přepíše
se po volbě *Konfigurace → Uložit nastavení*.

### Proxy pro připojení k AI

Toto nastavení používá RCommander při vyhledávání modelů v Ollamě, jejich
ověřování a chatu. Po úpravě volitelné sekce `[proxy]` v souboru
`settings.toml` restartujte RCommander.

```toml
[proxy]
mode = "manual"
endpoint = "http://proxy.example:8080"
bypass = "localhost,.internal.example,[::1]:11434"
```

Použijte výchozí režim `system`, `environment` pro proměnné prostředí,
`manual` pro ruční zadání HTTP proxy nebo `direct`, pokud pravidla dovolují
přímé připojení. Windows kontroluje nastavení WinHTTP pro celý počítač i
statickou proxy aktuálního uživatele. Na ostatních systémech čte režim
`system` proměnné prostředí. Povinná proxy ve Windows má přednost. Povinná
proxy z prostředí blokuje odlišné ruční nebo přímé nastavení. PAC a vzdálené
vyhledání WPAD ve Windows zatím končí chybou. K místní Ollamě se RCommander
připojuje přímo, pokud to pravidla dovolují.

Názvy proměnných malými písmeny `http_proxy`, `https_proxy` a `no_proxy`
mají přednost před velkými. V prostředí CGI se `HTTP_PROXY` ignoruje.
`NO_PROXY` a ruční `bypass` přijímají názvy serverů a doménové přípony
oddělené čárkami, přesné IP adresy, volitelné porty, `*` pro všechny servery
a `<local>` pro názvy bez tečky. K IPv6 s portem použijte hranaté závorky.
Rozsahy CIDR a jiné zástupné vzory než počáteční `*.` nejsou podporované.

Zadejte adresu proxy bez uživatelského jména a hesla. Podporováno je
předávání HTTP a tunel HTTPS přes CONNECT. Požadavek na ověření nebo selhání
spojení pokus ukončí. TLS používá systémové důvěryhodné certifikáty včetně
případné nainstalované firemní certifikační autority. Pokud proxy vyžaduje
integrované přihlášení, obraťte se na správce.

## Stavový řádek, alerty a zvuky

Stavový řádek není dekorace: **nikdy neumlká, dokud se něco děje**. Připojení říká, ve
kterém kroku je, přenos ukazuje procenta a aktuální soubor, běžící hledání i přemýšlející
agent to také řeknou — každé s otáčejícím se indikátorem. „Nic se nestalo" je jediná
zpráva, kterou správce souborů nesmí poslat.

Chyba je **alert**: objeví se barvou varování v horní části stavového řádku, má `!` na
začátku a po pár sekundách se skryje. Dokončená odpověď se objeví stejně, jen s
fajfkou a zmizí dřív.

Zvuky jsou volitelné a úspěchy jsou ve výchozím stavu tiché (`[sounds]` v nastavení
nebo *Konfigurace → Možnosti → Zobrazení*):

| Nastavení | Výchozí | Co dělá |
| --- | --- | --- |
| `enabled` | zapnuto | hlavní vypínač |
| `on_error` | zapnuto | zvuk, když operace selže |
| `on_disconnect` | zapnuto | zvuk, když spadne spojení |
| `on_agent_done` | **vypnuto** | zvuk, když agent dokončí odpověď |

Správce souborů, který pípne u každého kopírování, je správce, kterého si lidé úplně
vypnou — a pak jim unikne chyba. Proto je úspěch ve výchozím stavu tichý. Zvuky jsou
systémové (události freedesktop na Linuxu, systémové soubory na macOS, generovaný tón na
Windows), takže se nic nestahuje a nic nedodatečně neinstaluje. *Vyzkoušet zvuk chyby*
zahraje přesně to, co by zahrála chyba.

Protože je zvuk jen oznámení, všechno, co ohlašuje, je i napsané: počítač s vypnutými
reproduktory o nic nepřijde.

## Zabezpečení

Stránka *Zabezpečení* rozhoduje, co agent smí. Platí jen pro agenta: vaše vlastní
klikání v panelech se jí neřídí, protože správce souborů, který by si sám sebe
ptal na povolení, by se nedal používat.

### Dialog schválení

Když žádost potřebuje schválení — git push od agenta, mazání mimo sdílenou
složku, akce se zvýšenými právy — objeví se dialog, který pojmenuje původce,
operaci, cíl a kam data půjdou, a pak vypíše **co souhlas znamená** lidsky
(„Data opustí tento počítač. Vzdálený server si kopii ponechá, i když tu svou
smažete.“). Nabídne tři odpovědi:

| Volba | Co se stane |
| --- | --- |
| **Povolit nyní** | tato jedna žádost proběhne; příští se zase zeptá |
| **Povolit v této relaci** | všechny žádosti této operace běží bez ptaní až do ukončení programu nebo do stisku *Zastavit všechno hned* |
| **Povolit vždy…** | otevře se **druhé okno** s přesným rozsahem, upozorněním, že se rozhodnutí zapíše do `settings.toml`, a políčkem, kam musíte napsat `yes`, než jde *Odeslat* stisknout |

Napsané slovo je schválně zpomalovací práh: klik může být omyl, napsané `yes`
ne. Není to divadlo — je to rozdíl mezi jedním a dvěma dialogy a hlavně to dělá
cestu zpět snadno najitelnou, protože stejná stránka vypisuje každé trvalé
povolení s tlačítkem *Vzít zpět*.

### Co trvalé povolení neumí

- Neodemkne cestu na **seznamu zákazů** (`~/.ssh`, vnitřnosti `.git`, …).
- Nerozšíří profil: politika `sandbox` akce se zvýšenými právy vůbec nenabízí,
  takže je nemůže ani předem schválit.
- Neschová se. Každé použití zapíše do auditu grant, který ho povolil, a hashový
  řetěz logu ukáže, jestli se do něj zasahovalo.

### Stránky

- **Úložiště údajů (klíčenka)** — jestli je šifrované úložiště odemčené (s počtem
  tajemství), uzamčené, nebo ještě nevytvořené, a jedno tlačítko pro odemčení,
  vytvoření či uzamčení. Funkce, která potřebuje tajemství (token Hugging Face,
  klíč API, token GitHubu, uložené heslo připojení), otevře stejný formulář přímo,
  když je úložiště uzamčené nebo chybí, vysvětlí proč a po dokončení se vrátí do
  okna či stránky, odkud přišla.
- **Kdo agent je** — profil oprávnění (`sandbox`, `user`, `privileged`), každý
  s jednou poctivou větou.
- **Vždy se zeptat před** — operace, které otevřou dialog i tehdy, když je
  pokrývá grant. Nezaškrtnout nic neznamená „nic se neptej“: bezpečný výchozí
  seznam (`execute`, `publish`, `privileged`) se vrátí.
- **Povoleno trvale** — uložená předběžná schválení s datem a možností odebrání.
- **Povoleno pro tuto relaci** — co současný běh povolil, s tlačítkem *Zastavit
  všechno hned*, které to vyčistí i zruší granty relace.
- **Auditní log** — kolik rozhodnutí je zaznamenaných a jestli je hashový řetěz
  v pořádku; poslední řádek je vidět, takže je hned jasné, co se právě stalo.

## Přenosné použití

Nastavte `RCOMMANDER_CONFIG_DIR` na adresář vedle spustitelného souboru a celá
konfigurace — nastavení, oblíbené adresáře, historie, uložená FTP připojení —
zůstane s vaší instalací, například na USB disku.

## Obnovení výchozích hodnot

*Konfigurace → Možnosti → Nebezpečné* obsahuje tovární obnovení. Každá položka se
ještě jednou zeptá, a seznam u ní říká, co přesně se ztratí:

| Obnovení | Co smaže |
| --- | --- |
| Tovární nastavení | všechna nastavení, klávesovou mapu i soubor nastavení |
| Záložky, historie a hotlist | přebytečné záložky, navštívené adresáře, historii příkazů, hotlist |
| Důvěryhodné klíče SSH | `known_hosts`, takže příští připojení se zeptá znovu |
| Uložené přihlašovací údaje | `secrets.enc` včetně hlavního hesla |
| Vše | vše výše uvedené a navíc uloženou relaci |

První dvě jsou neškodné: na soubory na disku nesahají. Zbývající tři mažou data,
která už nelze obnovit — o to právě jde: zapomenuté hlavní heslo nemá jinou cestu
než úložiště smazat.

Ruční smazání `settings.toml` odpovídá první položce; pokud jste si přizpůsobili
klávesovou mapu, nejprve si pořiďte kopii.
