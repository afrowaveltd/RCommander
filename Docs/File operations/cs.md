# Operace se soubory

## Kopírování a přesun

`F5` kopíruje, `F6` přesouvá. Oba příkazy otevřou dialog s cílem předvyplněným
z cílového panelu — můžete napsat jinou cestu. Volby dialogu:

- **zachovat časy** — ponechá původní čas změny,
- **ověřit** — znovu přečte zapsaná data a porovná je se zdrojem,
- **režim přepisu** — nahradit, přeskočit, automaticky přejmenovat nový soubor,
  nebo u každého existujícího souboru skončit chybou,
- **na pozadí** — přesun do fronty na pozadí, takže panely zůstanou použitelné.
  Plánování a zápis do databáze nyní běží mimo vlákno rozhraní, takže okno zůstává
  odezivé.
- **priorita** (0–9) a **limit rychlosti** (MiB/s, prázdné = bez limitu). Priorita řídí
  plánovač s omezenou kapacitou: nejvýše dva aktivní pracovníci a nejvýše jedna úloha na
  známý přenosový svazek, takže naléhavý malý dokument může převzít další ověřenou hranici
  souboru na sdíleném cíli a původní úloha pak automaticky pokračuje bez opakování hotových
  souborů. Změny priority se uplatní na další bezpečné hranici (nikdy uvnitř publikace,
  vrácení nebo úklidu zdroje); změny pro čekající úlohy platí hned. Změna limitu rychlosti
  za běhu působí do jednoho probuzení tempače (20 ms) a jednoho zápisového bloku; požadované
  a účinné nastavení se zobrazují odděleně. Správce přenosů ukazuje, proč úloha čeká (odmlka
  před opakováním, obsazený svazek, kapacita nebo dokončování velkého souboru). Neznámou
  topologii zařízení bere konzervativně jako jeden sdílený svazek; stejné účinné priority
  jdou v pořadí vzniku. Stárnutí zvyšuje čekající úloze prioritu o jeden stupeň za dvě
  kvalifikovaná předběhnutí: úloha musí být odeslaná, připravená k pokusu a vejít se do
  kapacity, zatímco před ní běží úloha s vyšší požadovanou prioritou (aktivita na jiném
  zablokovaném svazku nebo během odmlky před opakováním ji nestárne). Úloha s prioritou 0
  dosáhne účinné 9 po 18 kvalifikovaných předběhnutích, ale to je pokrok, nikoli bezpodmínečná
  lhůta 18 dispatchů: starší backlog priority 9 stále vyhraje při shodě podle času vzniku,
  nové příchozí úlohy prohrají. Správce obnovuje odlehčené souhrny úloh a plné detaily položek
  načítá jen pro výjimky nebo po stisku tlačítka Detaily. Naplánovaná úloha se nespustí jen uvolněním kapacity – spouští ji až výslovné
  spuštění nebo obnovení, které znovu ověří oprávnění, identity a rozhodnutí o cíli. Pomalé
  procházení adresářů lze ve správci zrušit; zrušení zastaví výčet mezi položkami a pozdní
  výsledek plánování se označí jako zastavený, nikdy se nezkopíruje.

Přesun v rámci jednoho souborového systému je přejmenování a je okamžitý; mezi
systémy se data zkopírují a zdroj se poté odstraní.

Publikace uchovává předchozí cíl v záloze vlastněné úlohou. Pokud nahrazení selže
nebo restart najde přerušenou publikaci, RCommander nejdřív sladí uložený záměr
se skutečnými soubory (identita, velikost, čas) a teprve potom odstraňuje dočasné
soubory; předchozí cíl bezpečně obnoví, jinak kopie zachová a oznámí, kde zůstaly.
Data souběžného zapisovatele se nepřepíšou. Append se po pádu nikdy neopakuje
naslepo a zdroj se nesmaže jen proto, že cílové bajty náhodou souhlasí. Úklid
odstraňuje pouze položky prokazatelně ověřené s platným publikovaným protějškem
a adresáře jen když jsou prázdné; nejisté nebo nově přidané položky zůstanou
a jsou nahlášeny. Starší kandidáti zálohy z v20 se pouze nahlásí k posouzení.

## Mazání

`F8` maže do koše platformy, pokud je k dispozici a je to v nastavení povoleno,
`Shift+F8` maže trvale. Oba příkazy se ptají na potvrzení, dokud potvrzování
nevypnete v nastavení.

## Vytváření a přejmenování

- `F7` vytvoří adresář ve zdrojovém panelu, `Shift+F7` v cílovém.
- `Shift+F6` přejmenuje na místě, `F6` přesune.
- Při kolizi a zvoleném přejmenování se automaticky vytvoří název s ` (2)`.

## Atributy a komentáře

*Změna atributů* přepíná příznaky jen pro čtení/skrytý/systém/archiv a na Linuxu
také unixová práva. `Ctrl+Z` upraví komentář souboru, který se ukládá do souboru
`descript.ion` v adresáři, a putuje tedy s vašimi soubory.

## Přerušení

Každá dlouhá operace zobrazuje průběh a lze ji přerušit; částečný výsledek
zůstane na disku a stavový řádek hlásí, co bylo dokončeno. Přerušená publikace
a okno po publikaci před uložením úspěchu se vyřeší z uložených důkazů; nejednoznačná
starší data zůstanou k ručnímu posouzení.

Na systémech bez funkčních pevných odkazů použije publikace vytvoření/rename
záložní cestu s výhradním vytvořením cíle a proudovým zápisem z přípravku. Pád
během tohoto zápisu může zanechat částečný vyhrazený cíl; obnova ohlásí konflikt
a zdroj/přípravek zachová bez přepsání cizího souboru.

Souběžné změny při poslední operaci se řeší vazbou na identitu a rename bez
přepsání: pokud editor uloží novou verzi pod jménem zdroje právě během jeho
odstraňování, nová verze zůstane na zdroji (nebo se ohlásí na zachované soukromé
cestě, je-li jméno obsazené), zatímco publikovaná verze zůstane v cíli. Cizí
soubor vytvořený v cíli během publikace, vrácení nebo obnovy se nikdy nepřepíše;
předchozí záloha cíle se zachová a ohlásí. MCP copy/move hlásí počty a chyby
přesně podle zadané úlohy. Pokryti jsou editory ukládající atomicky; zápis do
už otevřeného handle a systémy bez podpory no-replace mají limity popsané ve
zprávě CORE.UX.2 concurrent-last-operation.

Priorita (0–9) se vynucuje v procesovém plánovači s omezenou kapacitou (dva pracovníci,
jedna úloha na známý svazek); neznámá topologie sdílí konzervativní klíč. Samostatné CLI nemá
příkaz pro kopírování/přesun; MCP copy/move umí jen přepis (bez ověření, priority, limitu
rychlosti, zastavení při chybě, pauzy a hromadných akcí). Časový limit čekání MCP ohlásí
stále dohledatelnou úlohu a její stav, ale úlohu nezastaví, neoznačí za chybnou, neopakuje
ani nezduplikuje.

## Přenosy na pozadí

Zaškrtněte *na pozadí* v dialogu kopírování/přesunu (nebo si to nastavte jako
výchozí v *Konfigurace → Možnosti*) a přenos poběží ve vlákně na pozadí: panely
zůstanou použitelné, stavový řádek ukazuje souhrnný průběh a právě zapisovaný
soubor, a tlačítko *Zrušit* úlohu zastaví. Každá úloha kontroluje token zrušení
mezi bloky, takže zastavení je okamžité a částečný výsledek zůstane na disku.

## Drag & drop

Soubory přetažené z jiné aplikace (souborový manažer, archivátor, stažený soubor
z prohlížeče) na panel se zkopírují do adresáře toho panelu. Cílem je panel pod
kurzorem myši; přetažení mimo oba panely použije aktivní panel, takže se přetažení
nikdy neztratí.

Existující názvy se přetažením **nikdy nepřepíší**: příchozí soubor se uloží jako
`název (2).přípona`, takže nechtěné přetažení nic nezničí.

## Správce přenosů na pozadí

*Příkazy → Přenosy na pozadí* otevře okno se seznamem všech běžících úloh, každou
s vlastním pruhem průběhu, zapisovaným souborem, počtem hotových souborů
a tlačítkem `×`, které zruší jen tuto úlohu; tlačítko v záhlaví zruší všechny.
Okno zůstává použitelné i během přenosů, takže můžete spustit druhou kopii a
sledovat obě.

Stavový řádek ukazuje souhrnný průběh všech úloh s jediným tlačítkem pro zrušení,
což stačí pro obvyklý případ jednoho přenosu naráz.
