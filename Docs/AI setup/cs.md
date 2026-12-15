# Nastavení AI

Otevřete **Agent → Rychlé nastavení AI** nebo **Konfigurace → Rychlé nastavení
AI**. Průvodce vyhledá Ollamu v tomto počítači. Pokud není dostupná, spusťte
aplikaci Ollama nebo příkaz `ollama serve` a stiskněte **Další**. Pokud je seznam
prázdný, stáhněte v Ollamě místní model pro chat.

Vyberte nainstalovaný model a stisknutím tlačítka **Další** odešlete krátkou
zkušební zprávu. Průvodce ověří místní váhy modelu a při kontrole zobrazí
schopnosti hlášené poskytovatelem. Použije pevně danou zprávu, stejné limity
modelu a stejnou evidenci kvót jako chat. Při kontrole uvidíte adresu,
vyzkoušený model a pořadí modelů pro chat. Tlačítkem **Použít** nastavíte
vyzkoušený model jako první volbu. Tlačítkem **Otevřít chat** zahájíte konverzaci.

Tlačítkem **Zpět** změníte výběr. Tlačítkem **Zrušit** průvodce zavřete a
ponecháte stávající nastavení. Dokončený test se může započítat do kvóty
modelu. Průvodce respektuje stávající oprávnění, limity a zakázané položky.
Pokročilé nastavení najdete v **Konfigurace → Možnosti → Modely a směrování**.

V nabídce modelů můžete před uložením otestovat zvýrazněný model. Vyhledání
potvrdí, že ho Ollama uvádí v seznamu. Test ověří podrobnosti, zobrazí stav
načtení do paměti, pokud ho Ollama zná, a počká na textovou odpověď. Průvodce
i nabídka modelů používají pro generování nastavený interval čekání.
Aktivita poskytovatele může prodloužit čekání až na dvojnásobek intervalu.
Test zastavíte v nabídce modelů nebo zrušením průvodce. Test uložené položky
katalogu se započítá do její kvóty. U modelu mimo katalog se použije
původní zkušební dotaz.

## Diagnostika prostředí AI

Otevřete **Agent → Diagnostika prostředí AI** nebo **Konfigurace → Diagnostika
prostředí AI**. Průvodce zkontroluje nastavení, limity a evidenci kvót i bez
dostupného modelu. Kontroly poskytovatelů načítají seznamy modelů. Zapněte
kontroly MCP, chcete-li ověřit spojení a nabízené nástroje způsobilých serverů.
Kontrola může spustit nastavené programy MCP. Zapnutím kontroly vzdálených
adres zahrnete povolené adresy. Kontroly využívají uložená připojení a
neodesílají zprávy chatu ani nevolají nástroje MCP.

Každé zjištění uvádí stav, podklady a návrh opravy nebo ruční postup.
Označte jednotlivé opravy nebo stiskněte **Vybrat bezpečné opravy** a potom
**Další**. Po kontrole změn tlačítko **Použít** změny uloží a spustí nové
ověření. Tlačítko **Ověřit znovu** spustí kontrolu i bez změn. Pokud chybějí
podklady, nezkontrolované adresy mají stav Neznámé.

Pro sdílení zvolte **Kopírovat zprávu bez citlivých údajů**. Zpráva obsahuje
stavy a počty. Vynechává adresy poskytovatelů, názvy modelů a serverů,
příkazy, přihlašovací údaje a chybová hlášení serverů.

### Oprava existující konfigurace

Je-li vybraný místní model nebo jeho spojení vypnuté, Rychlé nastavení AI nabídne výslovné povolení s testem a přímý přechod do části Modely a směrování. Po návratu z nastavení zůstane výběr modelu zachován. Test ověřuje stažené místní váhy; změny se uloží až po kontrole a potvrzení. Povolením sdíleného spojení se mohou zpřístupnit další dříve povolené modely, na což průvodce upozorní. Ostatní nastavení modelů a oprávnění vzdáleného přístupu se nemění. Nejednoznačná spojení vyžadují ruční kontrolu.

## Spuštění místní inferenční služby

Místní engine — Strata nebo Ollama — nemusí být vždy spuštěný a požadavek na něj
pak selže na spojení. **Zobrazit → Poskytovatelé** nyní u každého místního
připojení uvádí, co zjistila poslední kontrola, a nabízí **Zkontrolovat službu**
a **Spustit službu**.

**Zkontrolovat službu** odešle jeden krátký požadavek pouze pro čtení na
nastavenou adresu a uvede jeden z stavů: neběží, spouští se, běží, na tomto
portu odpovídá jiná služba, není na tomto počítači, nebo se ji nepodařilo
zkontrolovat. Otevření pohledu nic neodesílá; jen tato akce ano.

**Spustit službu** připraví přesný příkaz a ukáže jej dřív, než se cokoli
spustí: program, jeho argumenty a konfiguraci spuštění, kterou použije. Spustí
se až po volbě **Ano**. Program se hledá na vaší cestě hledání a konfigurace
spuštění pochází z vlastního seznamu enginu, takže chybějící program nebo
konfigurace neodpovídající žádnému nainstalovanému modelu se odmítne s důvodem,
místo aby se spustila s odhadnutými argumenty. Nic se nestahuje, neinstaluje,
nenačítá ani neodkládá.

RCommander spuštěnou službu dohlíží: čeká s omezeným a zrušitelným limitem, dokud
adresa neodpoví jako tento engine, a službu zastaví při svém ukončení nebo po
volbě **Zastavit spuštěnou službu**. Služby, které jste spustili sami, se nikdy
nepřevezmou, nezastaví ani nerestartují — pohled jen uvede, že běží, a nechá vás
ji použít.

### Automatické určení umístění a automatické spuštění

RCommander zjišťuje, kde inference běží, místo aby se ptal. Stavový řádek pod
konverzací uvádí umístění odpovídajícího modelu — **Místní počítač**, **Místní síť**,
**Vzdálené nebo cloud** nebo **Zatím neověřeno** — a stejný údaj je v pohledu
Poskytovatelé i u každého modelu v Možnostech.

Zaškrtávací políčko místní/vzdálené neexistuje. Odpověď vychází z podkladů, od
nejsilnějšího: hostovaný poskytovatel je vzdálený bez ohledu na adresu; model označený
poskytovatelem jako cloudový zůstává vzdálený i přes místní server; to, co poskytovatel
uvede o vlastních vahách, má přednost před adresou; adresa loopback znamená tento
počítač; soukromá adresa znamená vaši síť, což není totéž; a prostý název hostitele se
nepřekládá, takže zůstává neověřený. Důvod zobrazíte najetím na stav.

„Povolení vzdálených modelů“ v nastavení agenta zůstává samostatným přepínačem: říká, co
je obecně dovoleno, nikdy ne to, co udělal konkrétní požadavek. Soukromé soubory a obsah
schránky se posuzují zvlášť a nadále vyžadují model, u kterého byly místní váhy ověřeny
pro daný požadavek.

**Ověřit možnosti modelu** v nastavení generování položí poskytovateli jeden dotaz pouze pro
čtení a oznámí, co lze změřit. Výsledek zůstává u modelu v **Modelech a trasách** s datem
kontroly: architektonické maximum modelu, efektivní okno hlášené runtime a strop výstupu,
když ho poskytovatel uvádí. I kontrola, která nic nehlásí, zaznamená, že proběhla. Záznam
je doklad, ne nastavení: nikdy nezvyšuje limit a změněný artefakt nebo přesměrované
připojení jej zruší.

Při schválení spuštění místního enginu můžete povolit i automatické spuštění, když ho
požadavek potřebuje. RCommander pak spustí přesně ten příkaz, který jste zkontrolovali,
bez dalšího dotazu, a zeptá se znovu, pokud se změní program, konfigurace spuštění,
argumenty nebo koncový bod. Váš dotaz se během spouštění uchová a odešle se, jakmile je
engine připraven, takže jej nemusíte psát dvakrát. Zkontrolovaný příkaz je vidět u
poskytovatele, ke kterému patří, a zastavení enginu spuštěného RCommanderem je vždy
dostupné bez zavření aplikace.

Engine, který jste spustili sami, RCommander nikdy nespustí, nezastaví ani nerestartuje.
Poskytovatel zaregistrovaný jako služba operačního systému je rozpoznán jako běžící a
použit; RCommander služby neinstaluje, nepovoluje ani nepřekonfiguruje.

### Okno zůstává použitelné, dokud model pracuje

Model může odpovídat sekundy, minuty nebo hodiny, včetně dlouhé postupné analýzy
jednoho velkého souboru. Okno je po celou dobu použitelné: můžete procházet oba panely,
posouvat přepis, zrušit požadavek, otevřít **Konfiguraci**, přepínat její karty a číst
náhledy tras, zatímco model stále pracuje.

Účtování požadavku probíhá ve dvou krátkých krocích místo jednoho dlouhého: rozpočet se
ověří a rezervuje před odesláním, požadavek pak běží bez držení zámku a výsledek se
zaúčtuje, až se vrátí. Proto **Modely a trasy** nemusí čekat na běžící požadavek.

Jeden důsledek je vidět, ne skrytý: zatímco je požadavek mezi těmito kroky, náhledy tras
upozorní, že jsou pozastaveny, dokud model odpovídá. Objeví se znovu, jakmile se
vyrovná. Žádné číslo se mezitím neodhaduje — rozpočet, který nelze přečíst, se
nezobrazuje jako plný.

Uložení konfigurace znovu načte rozpočty **na místě**, takže již běžící požadavek se
stále vyrovná proti rezervaci, kterou si vzal. Změna modelu, parametrů generování nebo
cíle se nikdy netýká již odeslaného požadavku; týká se následujícího.
