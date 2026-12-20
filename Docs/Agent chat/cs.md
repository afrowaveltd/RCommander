# Chat s agentem

Chat je rozhovor s jazykovým modelem přímo ve správci souborů, takže se můžete
zeptat na to, na co se právě díváte, aniž byste přepínali okna. Otevřete ho v
**Agent → Chat s agentem** nebo **Zobrazení → Chat s agentem**, případně příkazem `cm_AiChat`.

## Co umí

- Odpověď **proudí přímo do své zprávy** v transkriptu: text se objevuje tam,
  kde zůstane, už během generování. Odpověď analýzy je označená *Právě se čte —
  zatím neověřeno*, dokud není její rozsah přijat; přijaté zprávy zůstávají ve
  stejné zprávě. *Zastavit* nebo chyba zachová už zobrazený text a pod něj
  doplní důvod.
- Když turn selže nebo ho zastavíte, přesný prompt se vrátí do prázdného vstupu.
  Novější koncept se nikdy nepřepíše: selhaný prompt zůstane odložený vedle
  vstupu a jedním kliknutím se oba texty prohodí, takže můžete pokračovat
  kterýmkoli z nich. Prohození nic neodešle.
- Doplňující otázky mohou využít dřívější zprávy. U modelu s nastaveným
  limitem kontextu vybírá RCommander relevantní historii a může použít
  citace z předchozích výměn. Transkript zůstává celý. Soukromý kontext
  panelů a originálů zůstává místní.
- *Nový rozhovor* transkript vymaže a začne od začátku.
- `Enter` odešle, `Shift+Enter` přidá řádek — víceřádkové otázky tedy fungují.

## Kopírování kódu a návrat výstupu z terminálu

Po dokončení odpovědi použijte u bloku **Kopírovat kód**. Zkopíruje se
obsah bloku včetně původních mezer a konců řádků. **Kopírovat odpověď**
zkopíruje danou zprávu v Markdownu. **Kopírovat odpověď do schránky** vedle
volby **Vložit text ze schránky** zkopíruje poslední odpověď v Markdownu.
Po sloučení zjištění z analýzy originálu se zkopíruje výsledná odpověď.
Do té doby lze přes **Kopírovat neúplnou odpověď do schránky** zkopírovat
potvrzená zjištění z jednotlivých úseků, i když se je nepodařilo sloučit.
Zkopírovaný text spravuje
operační systém. Před vložením do terminálu příkaz
zkontrolujte, zejména pokud chat upozorní na více řádků nebo skryté řídicí
znaky. Kopírování funguje i při zakázaném spouštění příkazů agentem.

Příkaz spusťte sami a zkopírujte jeho výstup. Volba **Vložit text ze schránky**
přidá ke konceptu až 16 KiB textu označeného jako nedůvěryhodná data. Text
zkontrolujte, případně upravte a volbou **Odeslat** jej nabídněte k analýze
ověřenému místnímu modelu.

Máte-li už [ToClipboardTool](https://github.com/afrowaveltd/ToClipboardTool),
můžete výstup zároveň zobrazit a zkopírovat příkazem v Bash:

```bash
printf '%s\n' 'service=demo status=ok' | to-clipboard
```

V PowerShellu použijte:

```powershell
Write-Output 'service=demo status=ok' | Out-String | to-clipboard
```

Nástroj přepíše obsah schránky. Zachycený výstup si zkontrolujte po návratu
do chatu pomocí volby **Vložit text ze schránky**.

## V panelu, vedle souborů

Chat může být **v panelu** místo ve vlastním okně — to se hodí, když se rozhovor
týká adresáře, na který se díváte:

- *Agent → Chat v druhém panelu* nebo *Zobrazení → Chat v druhém panelu* (`cm_ChatPane`) dá chat do **pasivního**
  panelu, takže soubory, které jste četli, zůstanou na obrazovce. Panel s chatem
  převezme fokus. Obě volby najdete také v kontextové nabídce prázdné plochy
  souborového panelu. Opakování příkazu z panelu chatu ponechá soubory viditelné.
- `cm_SrcChat` / `cm_TrgChat` ho přepnou v konkrétním panelu.
- **Zobrazit soubory** v hlavičce panelu, v nabídce Agent nebo Zobrazení (pokud
  je chat v panelu otevřený) nebo příkaz `cm_ChatFiles` vrátí seznam — v obou
  panelech najednou, protože dva chat panely by nezbyly žádný seznam souborů.

Seznam se při zobrazení chatu nikam nezahazuje: přepnutí zpět vrátí stejný
adresář, stejný řádek kurzoru i stejné označení, takže otázka na „ten třetí
soubor" vás nepřipraví o místo. Okno i panel mohou být otevřené současně; sdílejí
jeden rozhovor a jeden model.

## Automatický kontext panelů

Model Ollama s místními vahami na smyčkovém připojení může s každým dotazem
dostat aktuální snímek protějšího panelu nebo obou panelů ze samostatného
okna. Snímek zahrnuje povolené místní adresáře, kurzor, označené názvy a nejvýše
24 viditelných položek na panel s názvem, druhem a velikostí. RCommander ověří
oprávnění ke čtení, vynechá odkazy a zkrátí dlouhé názvy. Když by snímek
překročil limit kontextu nebo kvótu modelu, lze odeslat samotný dotaz. Snímek
využívá metadata z výpisu a neuděluje oprávnění k souborům.

Pokud Ollama nepotvrdí místní váhy nebo poskytovatel běží jinde, RCommander
vynechá snímek i dřívější odpovědi, které by mohly obsahovat jeho metadata.
Před sdílením exportu chatu zkontrolujte citlivé názvy v odpovědích.


Metadata panelů zahrnují názvy a vlastnosti. Ověřený místní model s podporou
nástrojů může požádat o chráněné čtení jednoho vybraného originálu. Pokud model
vypíše volání jako text, RCommander použije stávající opakování se strukturovaným
voláním.

Když místní model použije nástroj pro čtení vybraného dokumentu, může dlouhou
stránku, sekci, oblast tabulky nebo snímek dostat po úryvcích do 8 KiB. Každý
úryvek nese revizi dokumentu a bajtový rozsah ve vytaženém textu. Nástroj modelu
vrací kurzor pro pokračování ve stejné části.

## Analýza velkého originálu

Vyberte jeden místní soubor v UTF-8 a použijte **Analyzovat agentem**.
Odešlete otázku, například „Které chyby se v protokolu opakují?“ U souborů
větších než 8 KiB RCommander v jedné dávce přečte a předá ověřenému místnímu
modelu až osm navazujících úryvků. Funguje i s modely bez podpory nástrojů.

Chat zobrazuje, že analýza zůstává místní, a uvádí počet zpracovaných bajtů.
V části **Podrobnosti analýzy** najdete připnutý zdroj, kódování textu a volbu
**Zpět do chatu**. Při spuštění otázky nebo pokračování se podrobnosti sbalí.
Znovu je můžete otevřít i během analýzy. Každý výsledek uvádí rozsah úryvku.
Malý překryv pomáhá spojit rozdělené záznamy. Každý požadavek
obsahuje krátké shrnutí dosavadní práce a uvedené rozsahy lze ověřit v
originálu. Úplné pokrytí znamená, že každý bajt byl předán úspěšně
dokončenému požadavku. Přesnost závěrů závisí na analýze modelu.

Po dávce nebo po zastavení použijte **Pokračovat v analýze**. Při navigaci
zůstává zdroj připnutý a rozepsaný text se při pokračování zachová. Změna,
nahrazení, odstranění nebo odepření přístupu postup zastaví. Chcete-li
analyzovat novou verzi, vyberte ji a odešlete novou otázku. Pokračování
je dostupné v aktuálním chatu. Originál se pouze čte.

Z vybraného PDF RCommander získává text pomocí Poppleru a uvádí pokrytí
ve stránkách. Před odesláním textu stránek nebo použitím jejich zjištění
ve shrnutí chatu porovnává obsah PDF se zaznamenanou verzí. Zjištěná změna
vyřadí uložené pokrytí a zjištění z probíhající analýzy. Analýza ostatních
vybraných zdrojů může pokračovat. Chcete-li zahrnout novou verzi PDF, vyberte
ji a spusťte novou analýzu.

U vybraných souborů DOCX a ODT chat uvádí pokrytí po sekcích vymezených
nadpisy. U XLSX a ODS uvádí rozsahy buněk a u PPTX a ODP čísla snímků.
RCommander získává jejich text místně. Analýza ODS může citovat uložené
hodnoty buněk i vzorce. Vzorce se při čtení nevyhodnocují.

Pokud je text stránky, sekce, rozsahu buněk nebo snímku větší než jeden
požadavek, čte se po částech. Každé zjištění uvede část a její bajtový rozsah,
jednotka se počítá za přečtenou až po dodání jejího posledního bajtu a změna
zdroje analýzu i tak zastaví.

Dokud zbývá nepřečtený obsah, volba **Shrnout dosud přečtené** sloučí
potvrzená zjištění a označí odpověď ověřeným rozsahem. Po částečné
odpovědi lze pokračovat ve čtení. Dřívější odpověď zůstane v chatu se svým
původním rozsahem. Volba **Ukončit analýzu** zastaví další čtení a slučování
zjištění pro danou otázku a zachová dostupné výsledky.

Po skončení čtení chat sloučí zjištění do jedné odpovědi na původní otázku.
Výsledná odpověď se průběžně píše do své zprávy s označením **Sestavuji
odpověď…** a hotový text nahradí stejný řádek. Pokud jediná zpráva pokrývá celý
jediný vybraný zdroj, použije se přímo jako odpověď. Když se sloučení nezdaří, volba **Zkusit syntézu znovu** znovu
ověří zdroje a využije potvrzená zjištění, pokud jsou zdroje a oprávnění pro
poskytovatele stále platné. Zprávy z jednotlivých úseků zůstávají v chatu
k nahlédnutí.

Označené soubory mají přednost před souborem pod kurzorem. Pokud vyberete nový
zdroj a odešlete další otázku, chat zobrazí přesné cesty pro volby **Přidat**
a **Nahradit**. Volba platí pro zobrazené cesty i tehdy, když mezitím přejdete
jinam. Volba **Ponechat stávající** si posouzený výběr zapamatuje. Odebraný
zdroj se už nepoužije v dalších požadavcích ani při tvorbě dokumentu. V
analýze ostatních zdrojů můžete pokračovat od potvrzené pozice.

Volbou **Odeslat** spustíte analýzu vybraných souborů na tomto zařízení.
Chcete-li použít zapamatovaný vzdálený model, před odesláním zaškrtněte
**Použít vzdálený model**. V potvrzení se zobrazí cíl, vybrané soubory a
otázka. Volbou **Ano** odešlete tutéž úlohu, volba **Ne** ponechá koncept.
Chcete-li jej zpracovat místně, odešlete ho s prázdným zaškrtávacím políčkem.
Pokud si nejste jisti citlivostí údajů, zvolte **Ne**.

Při analýze originálu poskytovatel obdrží úryvky souborů a poznatky potřebné
k pokračování stejné analýzy. Malý pracovní prostor s textovými soubory lze
odeslat v jednom požadavku. U většího pracovního prostoru pokrývá jeden souhlas postupné dávky
potvrzené otázky včetně poznatků, které využijí další dávky. Potvrzení
zobrazuje soubory, poskytovatele, časový limit a maximální počet požadavků.
Změny souborů, otázky nebo cíle vyžadují nové potvrzení. Po vypršení
souhlasu nebo novém spuštění RCommander se před dalším odesláním zeptá
znovu. Volba **Zastavit** ukončí aktuální požadavek. Volba **Odebrat
oprávnění ke vzdálené analýze** ukončí platnost souhlasu pro další požadavky.

V Linuxu a Windows čte analýza pracovního prostoru kopie PDF, DOCX/ODT,
XLSX/ODS a PPTX/ODP po stránkách, oddílech, rozsazích buněk nebo snímcích.
U textových souborů uvádí pokrytí v bajtech. Když výběr kombinuje různé
jednotky, počítá zdroje. Čtení textu z PDF vyžaduje Poppler. Potvrzení
vzdálené analýzy se vztahuje i na získaný text. Dokumenty lze číst při
analýze. Úpravy v pracovním prostoru pracují s textovými kopiemi.

RCommander čte velké pracovní prostory po úsecích podle kapacity zvoleného
místního nebo schváleného vzdáleného modelu. Postupuje automaticky a
ukládá každý potvrzený úsek. Volba **Pozastavit** po dokončení uloží
právě zpracovávaný úsek a počká před zahájením dalšího. Volba **Zastavit**
zruší aktuální požadavek a zachová poslední potvrzený úsek. Volbou
**Pokračovat v analýze** navážete po pozastavení, zastavení nebo přerušení
spojení s poskytovatelem. Pokud se kopie změní, spusťte analýzu znovu.
Volba **Vytvořit dokument** spojí výsledky z pracovních kopií do jednoho
návrhu. Sestaví výsledky pro jednotlivé soubory, zpracuje vztahy mezi nimi
a připraví souhrn projektu v požadavcích odpovídajících kapacitě místního
modelu. Návrh uvádí potvrzené rozsahy bajtů, podle kterých můžete ověřit
závěry a domněnky modelu. Před uložením zkontrolujte návrh, pokrytí zdrojů
a cíl.

Průběžná analýza pracovního prostoru ukládá každý potvrzený rozsah. Po
opětovném spuštění zvolte **Agent → Obnovit analýzu pracovního prostoru**.
Můžete zobrazit uložené výsledky, pokračovat, spustit analýzu od začátku nebo
ji zahodit. Před pokračováním RCommander ověří pracovní prostor i celý obsah
kopií. Pokud se kopie změnila, spusťte analýzu znovu. Zahození uložené
analýzy ponechá pracovní kopie.
Pokud se požadavek přerušil před uložením výsledku, RCommander ukáže dotčený
rozsah. Pokračováním se může tento rozsah odeslat znovu.

Volbou **Zpět do chatu** můžete ověřenému místnímu modelu položit doplňující
otázky k dřívějším výsledkům. Historie obsahuje cestu ke zdroji a rozsahy
úryvků. Návrat ukončí možnost pokračovat v rozpracované analýze. Pro novou
otázku vyžadující průchod souborem nebo pro jeho novější verzi spusťte novou
analýzu.

Chcete-li z prověřených zdrojů vytvořit dokument, napište zadání a zvolte
**Vytvořit dokument**. Před vytvořením zkontrolujte návrh, přesnou cílovou
cestu a pokrytí zdrojů. Pokračování analýzy nemění pokrytí v již připraveném
návrhu. Zvolte složku v oblasti s povoleným zápisem. V Linuxu vám musí cílová
složka patřit a ostatní do ní nesmějí mít právo zápisu. Složka s právem zápisu
pro skupinu je také odmítnuta, protože jiný člen by mohl soubor během zápisu
nahradit. Složka musí být běžný místní adresář bez symbolických odkazů v cestě.
Je-li složka odmítnuta, RCommander pojmenuje překážku i další krok: použijte
složku, kterou vlastníte a do které nikdo jiný nemůže zapisovat, nebo ve
Windows namapujte síťové sdílení na písmeno jednotky místo přímé cesty
`\\server\share`.

Je-li v cíli už nějaký soubor, nabídne kontrola čtyři odpovědi:
**Přepsat (zachovat zálohu)**, **Přejmenovat automaticky**, **Nepřepisovat**
nebo název, který zadáte do pole cíle. Přepsání nahradí jen soubor zaznamenaný
při kontrole: RCommander zapíše ověřenou kopii vedle jako `name.backup`
(pokud tam záloha už je, tak `name_1.backup` a dále), kopii znovu přečte
a nahradí soubor atomicky. Existující záloha se nikdy nepřepisuje. Změnil-li
se nebo zmizel cíl po kontrole, nic se nepřepíše a kontrola se zeptá znovu.

## Umístění chatu

Volbou **Otevřít chat v samostatném okně** přesunete konverzaci z panelu
nebo pracovního okna. Samostatné okno používá ovládání pracovní plochy.
Zavřením okna nebo volbou **Vrátit chat do RCommanderu** se obnoví předchozí
umístění. Koncept i probíhající požadavky zůstanou v konverzaci.

## Modely

V nabídce modelu pod konceptem vyberte přesné připojení a model pro příští
otázku. Nabídka uvádí všechny známé modely ve čtyřech skupinách v tomto pořadí:
na tomto počítači, vzdálené, na tomto počítači vypnuté a vzdálené vypnuté.
Každý záznam uvádí poskytovatele, model a místo běhu, takže dva modely se
stejným názvem na různých připojeních zůstávají rozlišitelné. Vypnutý model je
ztlumený, ale stále volitelný: jedním kliknutím se zapne a vybere. Skutečně
nedostupný model — bez podpory textu, nenainstalovaný nebo nekompatibilní — je
neaktivní a uvede důvod; kliknutím se nic neinstaluje, neopravuje ani
nezpřístupňuje.

Chat si nezávisle pamatuje místní a vzdálený model i při změně konverzace nebo
po restartu. Vzdálený model vyberete po zaškrtnutí **Použít vzdálený
model**. Tato volba zůstává aktivní po odeslání i po odmítnutí souhlasu.
Po novém spuštění aplikace je aktivní místní režim. Během zpracování chat
ukazuje požadovaný model. U odpovědi zobrazuje identifikátor oznámený
službou Ollama. Pokud jej služba neuvede, zobrazí se, že odpovídající
model není znám.

**Automaticky** používá nastavené směrování v rámci zvoleného režimu.
U konkrétního místního modelu volba **Povolit náhradní model** dovolí zkusit
jiný ověřený místní model, pokud vybraný nemůže odpovědět. Nedostupný model
můžete nahradit výběrem jiného. Změny výběru platí pro nové požadavky.
Rozpracovaná úloha při potvrzení nebo pokračování zachová vybraný model.

Vzdálený model se použije pouze při požadavku, pro který je vzdálená analýza
povolena. U samostatné otázky se odešle její text. Předchozí konverzace,
text ze schránky, místní soubory a dřívější poznatky zůstanou v zařízení.
Soubory lze sdílet po potvrzení, které je výslovně vyjmenuje. Pokud nastavení
již běžný vzdálený chat umožňuje, u zadané otázky stačí zaškrtnout příslušné
políčko. Platný souhlas pokryje úseky a syntézu téže analýzy.

Ve starším profilu s jediným poskytovatelem lze v nabídce **Model** obnovit
seznam modelů. Nastavení připojení je dostupné z obou nabídek.


## Volitelné připojení Strata

Pokud již máte ve Strata načtený model, vyberte **Strata** v **Rychlém
nastavení AI** a spusťte místní ověření. V nastavení **Modely** můžete
také zvolit **Přidat připojení Strata**. Výchozí adresa je
`http://127.0.0.1:8080`. Nastavte adresu a port serveru a volbou pro
vyhledání modelů zjistíte načtený model. Nové položky zůstanou do kontroly
vypnuté. Pro místní server chráněný klíčem použijte **Zapamatovat klíč**.
Klíč patří konkrétnímu připojení a uloží se do úložiště přihlašovacích údajů.

Identita načteného modelu vychází z údajů serveru. Soukromá konverzace
vyžaduje místní adresu i doklad místního běhu modelu. Nastavení generování
vychází z ověřených schopností. Diagnostika samostatně ukáže dobu zpracování
vstupu, dobu generování a počet tokenů uvažování, pokud je server poskytne.

## Nastavení generování

Otevřete **Nastavení generování** vedle pole chatu. Vyberte model a připojení
a určete, zda se mají předvolby použít jen pro příští požadavek, pro všechny
požadavky tohoto modelu, nebo pro jeho aktuální úlohu (chat či analýzu
originálu). Jednorázová předvolba patří vybranému modelu a připojení. Pokud
model není dostupný, před použitím jiného modelu předvolbu upravte nebo zrušte.

Volba **Ověřit možnosti modelu** načte údaje o modelu bez odeslání otázky nebo
obsahu souboru. Nabídka ukáže podporované volby uvažování a přiděleného kontextu.
**Zdědit** ponechá rozhodnutí další vrstvě předvoleb. **Výchozí volba
poskytovatele** nechá rozhodnout server. Analýza souboru upřednostňuje přímou
odpověď nebo nízkou úroveň uvažování tam, kde to model podporuje. Běžný chat s
lokálním enginem, který umí přidělit kontext na požádání, si vyžádá vlastní
architektonický strop modelu, pokud ho tato paměť unese, s podlahou 65 536 tokenů
(nebo menší strop modelu). Nedědí už výchozích 4 096 od runneru; poskytovatel bez
této možnosti použije okno, které hlásí nebo máte nastavené.

Pracovní kontext je rozpočet, do kterého RCommander vkládá vstup a rezervu pro
výstup. **Použít doporučený kontext** vymaže jen přepisy pracovního/přiděleného
kontextu pro zvolený rozsah, ostatní nastavení výstupu, rezervy a uvažování
zachová; znovu se pak uplatní automatické doporučení. Při analýze souboru se řídí známým pracovním limitem. Při neznámé
kapacitě používá konzervativní rozpočet. Požadavek na přidělený kontext může
vyvolat nové načtení modelu a vyžádat více paměti.

Když velikost okna nezná model ani vaše nastavení, analýza dokumentu se jednou
zastaví a nabídne výběr (32K až 1M, s menšími volbami jen když vlastní metadata
modelu uvádějí nižší strop). Zvolená hodnota se uloží pro přesně toto připojení
a model jako váš pracovní předpoklad, nikoli jako potvrzené maximum
poskytovatele; stejná analýza pak pokračuje. **Teď ne** úlohu zachová a spustí
ji v konzervativním rozpočtu, který panel uvedl, bez uložení nastavení.

Běžná chatová zpráva se řídí stejným pravidlem, když okno skutečně není známé:
zpráva se neodešle, koncept zůstane v poli pro vstup a vy zvolíte pracovní okno
(nebo **Teď ne**, což nic neodešle a koncept zachová). Okno, které model hlásí,
eviduje katalog nebo jste nastavili, se použije bez dotazu i bez profilu
generování. Novější hlášení nahradí starší zaznamenanou hodnotu. Když
poskytovatel tah zastaví, poznámka uvede jeho vlastní důvod ukončení vedle
kategorie RCommanderu, takže kvótu, kontext, přenos i limit uvažování lze
rozlišit.

Pokud RCommander použil známý nebo nastavený limit kontextu, najdete po pokusu
o odeslání chatového požadavku jeho rozpočet v okně **Nastavení generování**.
Zobrazí se model, zdroj limitu, odhady pro instrukce, aktuální výměnu,
ponechanou historii a nástroje, rezervy a zbývající místo. Pokud se požadavek
nevešel, okno ukáže, která část překročila rozpočet. Spotřeba hlášená
poskytovatelem a rezervace kvóty při směrování mají v témže okně vlastní údaje.

Při postupné analýze a schvalování požadavků z volby **Navrhnout úpravy…** je rozpočet
dostupný v okně **Nastavení generování** i v **Podrobnostech analýzy**.
Zobrazuje pracovní okno a zdroj jeho limitu, rezervy na výstup a počty bajtů
v posledním připraveném rozsahu pro instrukce, text zdroje, přesah a návaznost.
Pro odhad zbývajícího místa používá čtečka konzervativní výpočet v bajtech.
Požadavek na sloučení zpráv uvádí svou fázi, přesné vstupní bajty rozdělené na
instrukce s cílem a na podklady, které nese, dále rezervu na výstup a zbývající
místo. U schváleného přenosu se zobrazí také limity pro vstupní text a zakódovaný
požadavek. Když rozsah nelze připravit, zůstanou viditelné rozpočet i důvod
odmítnutí spolu s tím, co pokus naměřil: kolik bajtů už zabírají instrukce,
kolik chtěl rozsah nést, kolik místa skutečně zbylo, jaké minimum rozsah
potřebuje a kolik místa zbylo ve schváleném přenosu, pokud se použil.
Odmítnutý pokus nic neodešle.

## Práce v projektu

V povolené složce si zkuste vyžádat soubor `Hello.ps1` s jediným řádkem
`Write-Output 'Ahoj'` a jeho zpětné přečtení bez spuštění. Po vytvoření souboru
vestavěným nástrojem vypíše RC **Soubor vytvořen**, relativní cestu a počet
bajtů. Samotná ukázka kódu v chatu složku nijak nezmění. Po přerušení před
dalším pokusem složku zkontrolujte. Zápis mohl proběhnout úspěšně, i když
následující odpověď modelu selhala.

U vzdáleného požadavku schváleného v dialogu pro sdílení dat nemá model
k dispozici souborové nástroje. Nastavená velikost kontextu pro chat omezuje
množství odesílaného textu. Paměť na serveru tím nezměníte. Vyčerpá-li model
výstup už při uvažování, zkontrolujte nastavení generování. Když model
v pokračování znovu otevře stejný blok kódu, RC ponechá dosavadní část
a upozorní na neúplnou odpověď.

Volba **Nechat asistenta pracovat v této složce** v nabídce agenta u panelu
soubory předá aktuálnímu úkolu jednu složku. Je to jedno rozhodnutí: uvnitř té
složky smí asistent číst, hledat a měnit soubory, a to bez dalšího dotazu u
každé úpravy. Vše ostatní zůstává mimo grant — nemůže spustit program, smazat
soubor ani cokoli poslat z tohoto počítače, a cesta mimo složku se odmítne dřív,
než se cokoli zapíše.

Před schválením zkontrolujte složku, model a adresu místního poskytovatele.
Konverzace zůstane soukromá a vázaná na tohoto poskytovatele i po odebrání
přístupu k projektu. Pro jiného poskytovatele začněte novou konverzaci.

Každá změna je ukotvená: asistent pojmenuje přesný text, který nahrazuje, ten
musí být v souboru právě jednou a soubor musí být stále tou revizí, kterou
přečetl. Před zápisem vznikne ověřená záloha a odpověď obsahuje diff i novou
revizi.

Spuštění projektu je **samostatné** rozhodnutí. Když projekt deklaruje příkaz
pro build nebo test ve svém manifestu (`Cargo.toml`, `Makefile`, `package.json`,
`pyproject.toml`, `go.mod`), může asistent požádat o spuštění právě toho
příkazu — v kořeni projektu, bez shellu a bez dalších argumentů — a obyčejný
schvalovací dialog nejdřív pojmenuje celý příkaz. Povolení složky pro čtení a
úpravy nespouští provádění, sandbox profil ho nikdy nenabídne a výstup je
ohraničený s časovým limitem. Volba **Vzít projekt zpět** ve stejné nabídce
oprávnění odebere. Oprávnění také končí při vymazání nebo nahrazení konverzace,
odvolání oprávnění agenta a opětovném načtení bezpečnostních pravidel.

## Nástroje MCP v chatu

Při ukončení relace na stránce MCP, vymazání chatu nebo ukončení RCommanderu
se zobrazí potvrzení, pokud v živé relaci mohou být neuložené změny. Volbou
**Pokračovat v práci** můžete změny nejdřív uložit v aplikaci. Před ukončením
relace počkejte na odpověď nebo ji zastavte.

Pokud bráně chybí známá aplikace Craft, chat nabídne oficiální ArtCraft Launcher
a informace o ověřeném vydání. Tlačítko **Teď ne** nabídku pro aktuální běh
skryje. Jakmile aplikaci zpřístupníte v Launcheru, zvolte **Ověřit přístup**.
RCommander před znovuotevřením živé brány požádá o potvrzení a ověří, že
aplikace skutečně nabízí nástroje. Podporované soubory můžete prohlížet i
místně klávesou F3.

U příkazů PdfCraft může brána vrátit schéma parametrů pro otevřený dokument.
RCommander podle něj kontroluje povinné hodnoty, jejich typy a rozsahy a před
spuštěním příkazu ověří stejný dotaz na katalog. GridCraft zatím poskytuje
textové popisy parametrů. Jeho katalog slouží k ověření názvů a dostupnosti
příkazů.

Model s podporou volání nástrojů může požádat o nástroj z katalogu MCP.
Při směrování dostane schémata nástrojů pouze model se schopností ToolCalling;
textový model může dál odpovídat na běžné otázky.
RCommander zkontroluje oprávnění a důvěru k nástroji, v případě potřeby si vyžádá
schválení a rozhodnutí zapíše do auditu. Před odesláním volání zkontroluje
nastavení serveru, porovná aktuální definici nástroje s katalogem a ověří
argumenty. Při změně definice nebo po přechodu ze starší verze zvolte na stránce
**MCP servery** v nastavení tlačítko **Vyhledat nástroje**. Viz *MCP agenti*.

Pokud katalog obsahuje víc nástrojů, než se vejde do nabídky, nebo nástroj,
jehož přesná definice tu není k dispozici, dostane asistent navíc dva malé
vyhledávací nástroje: `find_capabilities` prohledá katalog podle toho, co nástroj
dělá, a vrátí krátké kandidáty, a `describe_capability` vrátí jednu přesnou
definici. Hledání nic nespouští, neodhaluje obsah souborů a nemění žádnou
odpověď; popsaná definice jde zavolat v dalším kole a platí pro ni stejná
důvěra a pravidla jako pro každé jiné volání. Nástroj, který vlastník zakázal,
se takto nikdy nenabídne a definice, která se od popsání změnila, se odmítne
místo aby se nahradila jinou. Hledání bez slov vypíše rodiny, které katalog
skutečně má, a hledání bez výsledku je pojmenuje, takže užitečná slovní zásoba
nikdy není hádáním. Instalace, kde se všechny nástroje vejdou, za to
neplatí nic: dvojice se nabízí jen tehdy, když je něco nedostupné.

Při směrování má každé kolo modelu vlastní rezervaci tokenů. Další kolo dostane
výsledek nástroje jako data a odhad tokenů vychází z doplněného rozhovoru. Audit
u rozhodnutí a výsledků nástrojů uvádí použitý model a připojení k poskytovateli.

Tlačítko *Zastavit* ponechá dosud přijatý text a zablokuje přijímání dalších
volání k odeslání. Dříve přijaté volání může ještě doběhnout a provést změny.

## Pokračování po přerušení

RCommander drží jeden průběžný obnovovací bod pro aktuální konverzaci. Obsahuje
koncept, přijatý přepis, model, který odpovídal, a označení místních důkazů;
nikdy neobsahuje přihlašovací údaje ani soukromé uvažování poskytovatele.

Po restartu se nedokončená práce vrátí ke kontrole: koncept, nebo otázka, na
kterou se ještě odpovídalo. Přepis i pole pro vstup se obnoví s krátkou
poznámkou a nic se neodešle automaticky. Pokud už část odpovědi dorazila,
zůstane zachovaná a je výslovně označená jako přerušená, nevydává se za
dokončenou. Otázka, která mířila ke vzdálenému
poskytovateli, projde znovu obvyklou kontrolou, protože dřívější souhlas se
znovu nepoužívá. Účtenka posledního odpovězeného tahu — které připojení ji
vydalo a kolik se naúčtovalo — zůstává u záznamu a čekající rozhodnutí (okno,
vzdálená kontrola nebo volba zdrojů) se ohlásí jako neobnovené, místo aby se
potichu znovu schválilo. Konverzace, která skončila čistě s prázdným vstupem, se při
každém startu znovu neotevírá. Obnovená konverzace s místními důkazy zůstává
soukromá. Pokud uložený záznam nelze přečíst, aplikace to ohlásí, ponechá soubor
k prohlédnutí a začne nový záznam, místo aby zablokovala každé odeslání.
Dokončené automatické záznamy se uchovávají 90 dní (nejnovějších 20 vždy);
koncepty, nedokončené tahy, nečitelné záznamy ani pojmenované snapshoty se při
tomto úklidu nikdy nemažou.

Tlačítko **Snapshoty…** uloží pojmenovanou kopii současného přepisu i konceptu
do stejného profilu. Okno vypisuje pojmenované kopie ze všech konverzací, takže
snapshot zůstane dostupný i po čistém restartu, který začne novou konverzaci.
Název může být v češtině. Obnovení snapshotu se jednou zeptá, nahradí současný
přepis a koncept (a uloženou konverzaci udělá aktuální) a nikdy nic neodešle ani
nepoužije dřívější souhlas; smazání se také jednou ptá. Běžící odpověď je potřeba
před obnovením zastavit. Snapshoty jsou běžné místní soubory jako průběžný záznam
a aplikace je nešifruje. Pokud se přerušil krok nástroje, obnovený přepis
pojmenuje nástroj a řekne, že se už neopakoval; jeho argumenty ani výsledek
nejsou součástí záznamu. Pokud konverzace používala souborový workspace,
záznam si drží referenci s revizí; obnovení řekne, zda je workspace otevřený a
beze změny, liší se, nebo chybí — samo ho ale nikdy neotevře.

## Známá omezení

- Odpovědi se vykreslují jako Markdown — nadpisy, seznamy, tabulky, citace,
  řádkový kód i bloky kódu, a bloky kódu mají **zvýrazněnou syntaxi** pro Rust,
  C#, C/C++, Go, JavaScript/TypeScript, Python, SQL, TOML, JSON, Markdown,
  HTML/XML, CSS, PowerShell a Windows batch i POSIX shelly. Odkazy v odpovědi se
  kreslí jako text, nikoli otevírají.
- Transkript je jen v paměti. Zavřením RCommanderu rozhovor skončí; místní
  úložiště je v plánu.
- Nedokončená odpověď se vykresluje průběžně, takže Markdown tabulka nebo blok
  kódu může chvíli vypadat divně a srovná se, až dorazí zbytek řádku.

## Místnosti

**Agent → Místnost** (nebo `--room`) otevře skupinový chat. Seznam účastníků drží
vlastníka a agenty s jejich rolí, modelem a poskytovatelem. Composer umí oslovit
jednoho agenta veřejně, zeptat se všech v pořadí seznamu, poslat soukromou zprávu
nebo zvolit **Probrat společně**. Ztišení a pozastavení vyřadí agenta z dalšího
seznamu, historii ale nemažou.

**Probrat společně** je brána připravenosti: každý způsobilý agent musí výslovně
souhlasit, než začne společná práce. Přeskočení, timeout ani mlčení není souhlas
a nová otázka začíná novou bránu. Odpovědi agentů se v místnosti generují pro
**jednoho pojmenovaného agenta** z nakonfigurovaného katalogu: otázka jde jako
jeden prostý provider turn s tou částí přepisu, kterou agent smí číst. V tom
turnu nejsou nástroje ani workspace a vzdálený cíl stále vyžaduje nastavení
vzdálených modelů. Ruční agenti a agent bez nakonfigurovaného připojení zůstávají
na přeskočení; **Všichni** se postupně zeptá každého nakonfigurovaného agenta
v pořadí seznamu, jeden prostý turn po druhém.

Místnost se ukládá lokálně a po restartu se obnoví: účastníci, přepis i kola, ale
nikdy provider bindings ani credentials. Obnovené běžící kolo nic neodešle, dokud
nestisknete **Pokračovat**; oprávnění providera se obnoví jen tehdy, když má
aktuální katalog právě jednu odpovídající kombinaci poskytovatele a modelu.

Streamuje vždy jen aktuální mluvčí: jeho odpověď se v přepisu objevuje průběžně a
po dokončení se uloží jednou. **Přerušit teď** zruší stream a ponechá dosud
přijatý text označený jako *přerušeno*; kolo se zastaví a žádný další agent
nedostane slovo. Pozdní dokončení zastaveného streamu se odmítne. Přerušený tah
se uloží spolu s místností.

Během běžícího kola se veřejná zpráva, kterou pošlete, hned zapíše a zařadí na
další hranici tahu: současné kolo se ukončí a vaše otázka otevře nové kolo před
zbývajícími agenty; okno ukazuje, kolik jich čeká. Soukromá zpráva se do běžícího
kola nezařazuje — nejdřív kolo dokončete nebo přerušte — takže soukromá poznámka
nikdy potichu nezmění veřejný cíl.

Každý agent si staví vlastní pracovní pohled zpráv, které smí číst: společná
pravidla plus vlastní pokyny agenta, jeho vlastní odpovědi jako assistant tahy a
ostatní účastníci označení jako user tahy. Před tahem místnost změří kontextové
okno dané vazby, ponechá aktuální otázku a rezervuje prostor na odpověď; starší
viditelná historie se pro tohoto agenta jen zkrátí nebo vynechá, když se nevejde
— nikdy se neodstraní ze sdíleného přepisu ani z pohledu jiného agenta. Seznam
účastníků ukazuje využití tokenů posledního požadavku vůči oknu modelu a označí
zkrácenou historii. Pokud okno není známé nebo se otázka s pokyny nevejdou, nic
se neodešle a místnost řekne proč, takže je možné slot přeskočit nebo model
nastavit.

Když se starší viditelná historie stále nevejde, místnost vytvoří vlastní
verzovaný digest daného účastníka: deterministický výňatek nejstarších
viditelných úseků, jednu položku na zdrojovou zprávu, s číslem zprávy a autorem,
který zachová jména, čísla, otázky, omezení a rozhodnutí a vynechá výplň.
Nejnovější výměny zůstávají doslovně a novější zprávy se předají jednou, nikdy
se znovu nedigestují. Digest se uloží s místností, staví se z původních zpráv,
ne z dřívějšího digestu, a je vázán na vazbu poskytovatele, pro kterou vznikl;
změna vazby nebo zdroj, který už není čitelný, ho zahodí. Žádný jiný účastník
nedostane tento digest jako historii místnosti. Seznam účastníků ukazuje verzi
digestu a poslední pokrytou zprávu.
