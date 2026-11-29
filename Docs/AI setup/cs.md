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
