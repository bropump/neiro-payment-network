// Format arguments stay typed. Named values are passed explicitly at the call site.
macro_rules! localized_format {
    ($en:literal, $es:literal, $fr:literal, $zh:literal, $tw:literal, $ja:literal, $it:literal, $hi:literal, $pt:literal, $de:literal, $ko:literal; $($args:tt)*) => {{
        use $crate::language::Language;
        match $crate::language::effective() {
            Language::Spanish => format!($es, $($args)*),
            Language::French => format!($fr, $($args)*),
            Language::SimplifiedChinese => format!($zh, $($args)*),
            Language::TraditionalChinese => format!($tw, $($args)*),
            Language::Japanese => format!($ja, $($args)*),
            Language::Italian => format!($it, $($args)*),
            Language::Hindi => format!($hi, $($args)*),
            Language::Portuguese => format!($pt, $($args)*),
            Language::German => format!($de, $($args)*),
            Language::Korean => format!($ko, $($args)*),
            _ => format!($en, $($args)*),
        }
    }};
}

macro_rules! localized {
    ("Use {address} as the operator wallet? [y/N] ", $address:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Use {address} as the operator wallet? [y/N] ",
            "¿Usar {address} como billetera? [y/N] ",
            "Utiliser le compte {address} ? [y/N] ",
            "使用 {address} 作为运营钱包？ [y/N] ",
            "使用 {address} 作為營運錢包？ [y/N] ",
            "{address}を運営用ウォレットにしますか？ [y/N] ",
            "Usare {address} come wallet dell’operatore? [y/N] ",
            "{address} को ऑपरेटर वॉलेट बनाएँ? [y/N] ",
            "Usar {address} como carteira do operador? [y/N] ",
            "{address} als Betreiber-Wallet verwenden? [y/N] ",
            "{address} 주소를 운영자 지갑으로 사용하시겠습니까? [y/N] ";
            $($arg,)* address = $address,
        )
    };
    ("Mainnet verified. Saved {}." $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Mainnet verified. Saved {}.",
            "Red verificada. Se guardó {}.",
            "Réseau vérifié. {} enregistré.",
            "主网已验证。已保存 {}。",
            "主網已驗證。已儲存 {}。",
            "メインネットを検証し、{}を保存しました。",
            "Mainnet verificata. Salvato {}.",
            "मेननेट सत्यापित। {} सहेजा।",
            "Mainnet verificada. {} salvo.",
            "Mainnet geprüft. {} gespeichert.",
            "메인넷 검증 완료. {} 저장됨.";
            $($arg,)*
        )
    };
    ("{name} {} of {}", $name:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "{name} {} of {}",
            "{name} {} de {}",
            "{name} {} sur {}",
            "{name} 第 {} 项，共 {} 项",
            "{name} 第 {} 項，共 {} 項",
            "{name} {} / {}",
            "{name} {} di {}",
            "{name} {} / {}",
            "{name} {} de {}",
            "{name} {} von {}",
            "{name} {} / 전체 {}";
            $($arg,)* name = $name,
        )
    };
    ("   Up {}" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "   Up {}",
            "   Activo {}",
            "   Depuis {}",
            "   已运行 {}",
            "   已執行 {}",
            "   稼働時間 {}",
            "   Attivo da {}",
            "   चालू {}",
            "   Ativo há {}",
            "   Läuft seit {}",
            "   가동 시간 {}";
            $($arg,)*
        )
    };
    ("{} SOL needed to list" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "{} SOL needed to list",
            "Faltan {} SOL para publicar",
            "Il manque {} SOL pour publier",
            "登记需 {} SOL",
            "登記需 {} SOL",
            "登録に{} SOL必要",
            "Servono {} SOL per registrarsi",
            "लिस्टिंग के लिए {} SOL चाहिए",
            "São necessários {} SOL para listar",
            "{} SOL für Eintrag nötig",
            "등록에 {} SOL 필요";
            $($arg,)*
        )
    };
    ("Add {} SOL to continue." $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Add {} SOL to continue.",
            "Añade {} SOL para continuar.",
            "Ajoutez {} SOL pour continuer.",
            "请转入 {} SOL 以继续。",
            "請轉入 {} SOL 以繼續。",
            "続けるには{} SOLを入金してください。",
            "Aggiungi {} SOL per continuare.",
            "आगे बढ़ने के लिए {} SOL जोड़ें।",
            "Adicione {} SOL para continuar.",
            "Zahle zum Fortfahren {} SOL ein.",
            "계속하려면 {} SOL을 입금하세요.";
            $($arg,)*
        )
    };
    ("Orb receipt link {}." $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Orb receipt link {}.",
            "Enlace de Orb {}.",
            "Lien Orb {}.",
            "Orb 收据链接{}。",
            "Orb 收據連結{}。",
            "Orbの取引記録リンク{}。",
            "Link ricevuta Orb {}.",
            "Orb रसीद लिंक {}।",
            "Link do recibo no Orb {}.",
            "Orb-Beleglink {}.",
            "Orb 영수증 링크 {}.";
            $($arg,)*
        )
    };
    ("You pay      {} NEIRO" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "You pay      {} NEIRO",
            "Pagas        {} NEIRO",
            "Paiement     {} NEIRO",
            "支付金额    {} NEIRO",
            "支付金額    {} NEIRO",
            "支払額       {} NEIRO",
            "Paghi        {} NEIRO",
            "आप देंगे      {} NEIRO",
            "Você paga   {} NEIRO",
            "Du zahlst    {} NEIRO",
            "지불액      {} NEIRO";
            $($arg,)*
        )
    };
    ("Estimated    {} SOL" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Estimated    {} SOL",
            "Estimado     {} SOL",
            "Estimation   {} SOL",
            "预计到账    {} SOL",
            "預計到帳    {} SOL",
            "受取見込額   {} SOL",
            "Stima        {} SOL",
            "अनुमानित    {} SOL",
            "Estimativa  {} SOL",
            "Geschätzt    {} SOL",
            "예상액      {} SOL";
            $($arg,)*
        )
    };
    ("Minimum      {} SOL" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Minimum      {} SOL",
            "Mínimo       {} SOL",
            "Minimum      {} SOL",
            "最低到账    {} SOL",
            "最低到帳    {} SOL",
            "最低受取額   {} SOL",
            "Minimo       {} SOL",
            "न्यूनतम      {} SOL",
            "Mínimo      {} SOL",
            "Minimum      {} SOL",
            "최소액      {} SOL";
            $($arg,)*
        )
    };
    ("Network fee     {} SOL" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Network fee     {} SOL",
            "Tarifa de red   {} SOL",
            "Frais réseau    {} SOL",
            "网络费      {} SOL",
            "網路費      {} SOL",
            "ネットワーク手数料   {} SOL",
            "Commissione rete     {} SOL",
            "नेटवर्क शुल्क     {} SOL",
            "Taxa de rede         {} SOL",
            "Netzwerkgebühr    {} SOL",
            "네트워크 수수료   {} SOL";
            $($arg,)*
        )
    };
    ("Refundable rent {} SOL" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Refundable rent {} SOL",
            "Dep. reembols.  {} SOL",
            "Dépôt remboursé {} SOL",
            "可退租金    {} SOL",
            "可退租金    {} SOL",
            "返還可能なレント     {} SOL",
            "Riserva rimborsabile {} SOL",
            "वापसी योग्य किराया {} SOL",
            "Aluguel reembolsável {} SOL",
            "Erstattbare Rent  {} SOL",
            "환급 임대료       {} SOL";
            $($arg,)*
        )
    };
    ("Raydium · 0.5% slippage · {seconds}s remaining", $seconds:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Raydium · 0.5% slippage · {seconds}s remaining",
            "Raydium · 0,5 % de deslizamiento · quedan {seconds}s",
            "Raydium · glissement de 0,5 % · reste {seconds}s",
            "Raydium · 滑点 0.5% · 剩余 {seconds} 秒",
            "Raydium · 滑點 0.5% · 剩餘 {seconds} 秒",
            "Raydium · スリッページ0.5% · 残り{seconds}秒",
            "Raydium · slippage 0.5% · restano {seconds} s",
            "Raydium · 0.5% स्लिपेज · {seconds} सेकंड बाकी",
            "Raydium · slippage de 0.5% · restam {seconds} s",
            "Raydium · 0,5% Slippage · noch {seconds} s",
            "Raydium · 슬리피지 0.5% · {seconds}초 남음";
            $($arg,)* seconds = $seconds,
        )
    };
    ("Available   {} NEIRO" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Available   {} NEIRO",
            "Disponible   {} NEIRO",
            "Disponible   {} NEIRO",
            "可用   {} NEIRO",
            "可用   {} NEIRO",
            "利用可能額   {} NEIRO",
            "Disponibili   {} NEIRO",
            "उपलब्ध   {} NEIRO",
            "Disponível   {} NEIRO",
            "Verfügbar   {} NEIRO",
            "사용 가능   {} NEIRO";
            $($arg,)*
        )
    };
    ("Amount   {} NEIRO" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Amount   {} NEIRO",
            "Importe  {} NEIRO",
            "Montant  {} NEIRO",
            "金额   {} NEIRO",
            "金額   {} NEIRO",
            "金額         {} NEIRO",
            "Importo   {} NEIRO",
            "राशि   {} NEIRO",
            "Valor   {} NEIRO",
            "Betrag   {} NEIRO",
            "금액   {} NEIRO";
            $($arg,)*
        )
    };
    ("Last swap   {status}", $status:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Last swap   {status}",
            "Último cambio   {status}",
            "Dernier échange   {status}",
            "上次兑换   {status}",
            "上次兌換   {status}",
            "前回の交換   {status}",
            "Ultimo swap   {status}",
            "पिछला स्वैप   {status}",
            "Última troca   {status}",
            "Letzter Swap   {status}",
            "최근 스왑   {status}";
            $($arg,)* status = $status,
        )
    };
    ("{} NEIRO   ·   minimum {} SOL" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "{} NEIRO   ·   minimum {} SOL",
            "{} NEIRO   ·   mínimo {} SOL",
            "{} NEIRO   ·   minimum {} SOL",
            "{} NEIRO   ·   最低 {} SOL",
            "{} NEIRO   ·   最低 {} SOL",
            "{} NEIRO   ·   最低 {} SOL",
            "{} NEIRO   ·   minimo {} SOL",
            "{} NEIRO   ·   न्यूनतम {} SOL",
            "{} NEIRO   ·   mínimo {} SOL",
            "{} NEIRO   ·   mindestens {} SOL",
            "{} NEIRO   ·   최소 {} SOL";
            $($arg,)*
        )
    };
    ("Swap · {} NEIRO" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Swap · {} NEIRO",
            "Cambio · {} NEIRO",
            "Échange · {} NEIRO",
            "兑换 · {} NEIRO",
            "兌換 · {} NEIRO",
            "交換 · {} NEIRO",
            "Swap · {} NEIRO",
            "स्वैप · {} NEIRO",
            "Troca · {} NEIRO",
            "Swap · {} NEIRO",
            "스왑 · {} NEIRO";
            $($arg,)*
        )
    };
    ("Withdrawal · {}" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Withdrawal · {}",
            "Retiro · {}",
            "Retrait · {}",
            "提现 · {}",
            "提領 · {}",
            "出金 · {}",
            "Prelievo · {}",
            "निकासी · {}",
            "Saque · {}",
            "Auszahlung · {}",
            "출금 · {}";
            $($arg,)*
        )
    };
    ("QR needs {qw} columns × {qh} rows. Copy the address or enlarge the terminal.", $qw:ident, $qh:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "QR needs {qw} columns × {qh} rows. Copy the address or enlarge the terminal.",
            "El QR requiere {qw} columnas × {qh} filas. Copia la dirección o amplía la ventana.",
            "Le QR requiert {qw} colonnes × {qh} lignes. Copiez l’adresse ou agrandissez.",
            "二维码需要 {qw} 列 × {qh} 行。请复制地址或放大终端。",
            "QR 碼需要 {qw} 列 × {qh} 行。請複製地址或放大終端機。",
            "QRには{qw}列 × {qh}行が必要です。アドレスをコピーするかターミナルを広げてください。",
            "Per il QR servono {qw} colonne × {qh} righe. Copia l’indirizzo o allarga il terminale.",
            "QR के लिए {qw} कॉलम × {qh} पंक्तियाँ चाहिए। पता कॉपी करें या टर्मिनल बड़ा करें।",
            "O QR exige {qw} colunas × {qh} linhas. Copie o endereço ou amplie o terminal.",
            "QR-Code braucht {qw} Spalten × {qh} Zeilen. Kopiere die Adresse oder vergrößere das Terminal.",
            "QR 코드에 {qw}열 × {qh}행이 필요합니다. 주소를 복사하거나 터미널을 키우세요.";
            $($arg,)* qw = $qw, qh = $qh,
        )
    };
    ("Send   {}" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Send   {}",
            "Enviar   {}",
            "Envoyer   {}",
            "发送   {}",
            "發送   {}",
            "送金額    {}",
            "Invia   {}",
            "भेजें   {}",
            "Enviar   {}",
            "Senden   {}",
            "전송   {}";
            $($arg,)*
        )
    };
    ("Network fee              {}" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Network fee              {}",
            "Tarifa de red            {}",
            "Frais réseau             {}",
            "网络费           {}",
            "網路費           {}",
            "ネットワーク手数料   {}",
            "Commissione di rete         {}",
            "नेटवर्क शुल्क              {}",
            "Taxa de rede                {}",
            "Netzwerkgebühr           {}",
            "네트워크 수수료       {}";
            $($arg,)*
        )
    };
    ("Receiving account rent   {}" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Receiving account rent   {}",
            "Depósito de destino      {}",
            "Dépôt du destinataire    {}",
            "收款账户租金     {}",
            "收款帳戶租金     {}",
            "受取口座のレント     {}",
            "Riserva conto destinatario  {}",
            "प्राप्तकर्ता खाते का किराया   {}",
            "Aluguel da conta de destino {}",
            "Rent für Empfängerkonto  {}",
            "수취 계정 임대료      {}";
            $($arg,)*
        )
    };
    ("SOL left after withdrawal   {}" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "SOL left after withdrawal   {}",
            "SOL tras retirar            {}",
            "SOL après retrait           {}",
            "提现后剩余 SOL   {}",
            "提領後剩餘 SOL   {}",
            "出金後のSOL残高     {}",
            "SOL residui dopo prelievo   {}",
            "निकासी के बाद SOL   {}",
            "SOL restante após o saque   {}",
            "SOL nach Auszahlung      {}",
            "출금 후 남은 SOL      {}";
            $($arg,)*
        )
    };
    ("Available   {available}", $available:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Available   {available}",
            "Disponible   {available}",
            "Disponible   {available}",
            "可用   {available}",
            "可用   {available}",
            "利用可能額   {available}",
            "Disponibile   {available}",
            "उपलब्ध   {available}",
            "Disponível   {available}",
            "Verfügbar   {available}",
            "사용 가능   {available}";
            $($arg,)* available = $available,
        )
    };
    ("Amount in {}" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Amount in {}",
            "Importe en {}",
            "Montant en {}",
            "金额（{}）",
            "金額（{}）",
            "金額（{}）",
            "Importo in {}",
            "{} में राशि",
            "Valor em {}",
            "Betrag in {}",
            "금액 단위 {}";
            $($arg,)*
        )
    };
    ("Last withdrawal · {}\n{} → {}" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Last withdrawal · {}\n{} → {}",
            "Último retiro · {}\n{} → {}",
            "Dernier retrait · {}\n{} → {}",
            "上次提现 · {}\n{} → {}",
            "上次提領 · {}\n{} → {}",
            "前回の出金 · {}\n{} → {}",
            "Ultimo prelievo · {}\n{} → {}",
            "पिछली निकासी · {}\n{} → {}",
            "Último saque · {}\n{} → {}",
            "Letzte Auszahlung · {}\n{} → {}",
            "최근 출금 · {}\n{} → {}";
            $($arg,)*
        )
    };
    ("NPN {v} staged · npn update --install --sha256 <trusted digest>", $v:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "NPN {v} staged · npn update --install --sha256 <trusted digest>",
            "NPN {v} listo · npn update --install --sha256 <hash verificado>",
            "NPN {v} prêt · npn update --install --sha256 <empreinte vérifiée>",
            "NPN {v} 已就绪 · npn update --install --sha256 <trusted digest>",
            "NPN {v} 已就緒 · npn update --install --sha256 <trusted digest>",
            "NPN {v} 準備済み · npn update --install --sha256 <trusted digest>",
            "NPN {v} pronto · npn update --install --sha256 <trusted digest>",
            "NPN {v} तैयार · npn update --install --sha256 <विश्वसनीय हैश>",
            "NPN {v} preparado · npn update --install --sha256 <trusted digest>",
            "NPN {v} vorbereitet · npn update --install --sha256 <trusted digest>",
            "NPN {v} 준비됨 · npn update --install --sha256 <trusted digest>";
            $($arg,)* v = $v,
        )
    };
    ("NPN {} · no newer local build · checking Kora…" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "NPN {} · no newer local build · checking Kora…",
            "NPN {} · sin actualización local · comprobando Kora…",
            "NPN {} · à jour localement · vérification de Kora…",
            "NPN {} · 本地无更新版本 · 正在检查 Kora…",
            "NPN {} · 本機無更新版本 · 正在檢查 Kora…",
            "NPN {} · 新しいローカルビルドなし · Koraを確認中…",
            "NPN {} · nessuna versione locale più recente · verifica Kora…",
            "NPN {} · नया लोकल बिल्ड नहीं · Kora की जाँच…",
            "NPN {} · sem versão local mais recente · verificando Kora…",
            "NPN {} · kein neuerer lokaler Build · prüfe Kora…",
            "NPN {} · 더 최신인 로컬 빌드 없음 · Kora 확인 중…";
            $($arg,)*
        )
    };
    ("Listing confirmed {signature}", $signature:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Listing confirmed {signature}",
            "Registro confirmado {signature}",
            "Publication confirmée {signature}",
            "登记已确认 {signature}",
            "登記已確認 {signature}",
            "登録承認済み {signature}",
            "Registrazione confermata {signature}",
            "लिस्टिंग पुष्ट {signature}",
            "Listagem confirmada {signature}",
            "Eintrag bestätigt {signature}",
            "등록 확인됨 {signature}";
            $($arg,)* signature = $signature,
        )
    };
    ("Relay changed. Could not remember the installation’s relay. {error}", $error:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Relay changed. Could not remember the installation’s relay. {error}",
            "Relé cambiado. No se pudo guardar. {error}",
            "Relais modifié. Enregistrement impossible. {error}",
            "中继已更改。无法保存此安装实例的中继。{error}",
            "中繼已更改。無法儲存此安裝執行個體的中繼。{error}",
            "リレーを変更しましたが、この環境のリレーを記憶できませんでした。{error}",
            "Relay cambiato. Impossibile memorizzare il relay dell’installazione. {error}",
            "रिले बदला। इंस्टॉलेशन का रिले सहेज नहीं सके। {error}",
            "Relay alterado. Não foi possível salvar o relay da instalação. {error}",
            "Relay geändert. Das Relay dieser Installation konnte nicht gespeichert werden. {error}",
            "릴레이가 변경됐습니다. 이 설치의 릴레이를 저장하지 못했습니다. {error}";
            $($arg,)* error = $error,
        )
    };
    ("Could not read the local relay setup. {error}", $error:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Could not read the local relay setup. {error}",
            "No se pudo leer el relé local. {error}",
            "Lecture du relais local impossible. {error}",
            "无法读取本地中继设置。{error}",
            "無法讀取本機中繼設定。{error}",
            "ローカルのリレー設定を読み取れませんでした。{error}",
            "Impossibile leggere la configurazione locale del relay. {error}",
            "लोकल रिले सेटअप पढ़ नहीं सके। {error}",
            "Não foi possível ler a configuração local do relay. {error}",
            "Lokale Relay-Einrichtung nicht lesbar. {error}",
            "로컬 릴레이 설정을 읽지 못했습니다. {error}";
            $($arg,)* error = $error,
        )
    };
    ("Owner authentication unavailable: {msg}", $msg:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Owner authentication unavailable: {msg}",
            "Autenticación no disponible: {msg}",
            "Authentification indisponible : {msg}",
            "无法验证所有者身份：{msg}",
            "無法驗證擁有者身分：{msg}",
            "所有者認証を利用できません：{msg}",
            "Autenticazione del proprietario non disponibile: {msg}",
            "मालिक का सत्यापन उपलब्ध नहीं: {msg}",
            "Autenticação do proprietário indisponível: {msg}",
            "Eigentümerprüfung nicht verfügbar: {msg}",
            "소유자 인증 불가: {msg}";
            $($arg,)* msg = $msg,
        )
    };
    ("Owner authentication failed: {msg}", $msg:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Owner authentication failed: {msg}",
            "Autenticación fallida: {msg}",
            "Échec de l’authentification : {msg}",
            "所有者身份验证失败：{msg}",
            "擁有者身分驗證失敗：{msg}",
            "所有者認証に失敗しました：{msg}",
            "Autenticazione del proprietario non riuscita: {msg}",
            "मालिक का सत्यापन विफल: {msg}",
            "Falha na autenticação do proprietário: {msg}",
            "Eigentümerprüfung fehlgeschlagen: {msg}",
            "소유자 인증 실패: {msg}";
            $($arg,)* msg = $msg,
        )
    };
    ("Orb receipt link {copied}", $copied:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Orb receipt link {copied}",
            "Enlace de Orb {copied}",
            "Lien Orb {copied}",
            "Orb 收据链接{copied}",
            "Orb 收據連結{copied}",
            "Orbの取引記録リンク{copied}",
            "Link ricevuta Orb {copied}",
            "Orb रसीद लिंक {copied}",
            "Link do recibo no Orb {copied}",
            "Orb-Beleglink {copied}",
            "Orb 영수증 링크 {copied}";
            $($arg,)* copied = $copied,
        )
    };
    ("Wallet address {copied}", $copied:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Wallet address {copied}",
            "Dirección {copied}",
            "Adresse {copied}",
            "钱包地址{copied}",
            "錢包地址{copied}",
            "ウォレットアドレス{copied}",
            "Indirizzo wallet {copied}",
            "वॉलेट पता {copied}",
            "Endereço da carteira {copied}",
            "Wallet-Adresse {copied}",
            "지갑 주소 {copied}";
            $($arg,)* copied = $copied,
        )
    };
    ("Forget credentials for {address}? You will need to reconnect to use Privy again.", $address:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Forget credentials for {address}? You will need to reconnect to use Privy again.",
            "¿Olvidar los datos de {address}? Deberás reconectar Privy.",
            "Oublier les identifiants de {address} ? Il faudra reconnecter Privy.",
            "忘记 {address} 的凭据？再次使用 Privy 时需要重新连接。",
            "忘記 {address} 的憑證？再次使用 Privy 時需要重新連線。",
            "{address}の認証情報を削除しますか？Privyを再び使うには再接続が必要です。",
            "Dimenticare le credenziali di {address}? Dovrai riconnetterti per usare di nuovo Privy.",
            "{address} के क्रेडेंशियल भूलें? Privy इस्तेमाल करने के लिए फिर जुड़ना होगा।",
            "Esquecer credenciais de {address}? Será preciso se reconectar para usar o Privy de novo.",
            "Zugangsdaten für {address} entfernen? Für Privy musst du die Verbindung dann erneut herstellen.",
            "{address} 인증 정보를 삭제할까요? Privy를 다시 사용하려면 재연결해야 합니다.";
            $($arg,)* address = $address,
        )
    };
    ("Saved Privy wallet\n{address}\nPrivy signs operator payments, swaps and withdrawals.", $address:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Saved Privy wallet\n{address}\nPrivy signs operator payments, swaps and withdrawals.",
            "Billetera Privy guardada\n{address}\nPrivy firma pagos, cambios y retiros.",
            "Compte Privy enregistré\n{address}\nPrivy signe paiements, échanges et retraits.",
            "已保存的 Privy 钱包\n{address}\nPrivy 为运营节点的付款、兑换和提现签名。",
            "已儲存的 Privy 錢包\n{address}\nPrivy 為營運節點的付款、兌換和提領簽名。",
            "保存済みPrivyウォレット\n{address}\nPrivyが運営者の決済、スワップ、出金に署名します。",
            "Wallet Privy salvato\n{address}\nPrivy firma pagamenti, swap e prelievi dell’operatore.",
            "सहेजा Privy वॉलेट\n{address}\nPrivy ऑपरेटर के भुगतान, स्वैप और निकासी पर हस्ताक्षर करता है।",
            "Carteira Privy salva\n{address}\nO Privy assina pagamentos, trocas e saques do operador.",
            "Gespeicherte Privy-Wallet\n{address}\nPrivy signiert Zahlungen, Swaps und Auszahlungen des Betreibers.",
            "저장한 Privy 지갑\n{address}\nPrivy가 운영자 결제, 스왑 및 출금에 서명합니다.";
            $($arg,)* address = $address,
        )
    };
    ("Signature verified\n{address}\nUse wallet saves credentials in the OS credential store and restarts NPN with this address.", $address:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Signature verified\n{address}\nUse wallet saves credentials in the OS credential store and restarts NPN with this address.",
            "Firma verificada\n{address}\nUsar guarda los datos en el sistema y reinicia NPN con esta dirección.",
            "Signature vérifiée\n{address}\nUtiliser enregistre les identifiants sur le système et relance NPN avec cette adresse.",
            "签名已验证\n{address}\n选择“使用钱包”将凭据保存在系统凭据库中，并使用此地址重启 NPN。",
            "簽名已驗證\n{address}\n選擇「使用錢包」將憑證儲存在系統憑證儲存區中，並使用此地址重新啟動 NPN。",
            "署名検証済み\n{address}\n「ウォレットを使用」でOSの認証情報ストアに認証情報を保存し、このアドレスでNPNを再起動します。",
            "Firma verificata\n{address}\nUsa wallet salva le credenziali nell’archivio del sistema e riavvia NPN con questo indirizzo.",
            "हस्ताक्षर सत्यापित\n{address}\n‘वॉलेट इस्तेमाल करें’ से क्रेडेंशियल सिस्टम के सुरक्षित स्टोर में सहेजे जाएँगे और NPN इस पते से फिर शुरू होगा।",
            "Assinatura verificada\n{address}\nUsar carteira salva as credenciais no cofre do sistema e reinicia a NPN com este endereço.",
            "Signatur geprüft\n{address}\n„Wallet verwenden“ speichert die Zugangsdaten im Anmeldedatenspeicher des Systems und startet NPN mit dieser Adresse neu.",
            "서명 검증 완료\n{address}\n‘지갑 사용’을 선택하면 운영체제 인증 정보 저장소에 인증 정보를 저장하고 이 주소로 NPN을 다시 시작합니다.";
            $($arg,)* address = $address,
        )
    };
    ("{addr}\nForget this connection? Google keeps the key.", $addr:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "{addr}\nForget this connection? Google keeps the key.",
            "{addr}\n¿Olvidar la conexión? Google conserva la clave.",
            "{addr}\nOublier la connexion ? Google conserve la clé.",
            "{addr}\n忘记此连接？Google 将保留密钥。",
            "{addr}\n忘記此連線？Google 將保留金鑰。",
            "{addr}\nこの接続情報を削除しますか？鍵はGoogleに残ります。",
            "{addr}\nDimenticare questa connessione? Google conserva la chiave.",
            "{addr}\nकनेक्शन भूलें? कुंजी Google के पास रहेगी।",
            "{addr}\nEsquecer esta conexão? O Google mantém a chave.",
            "{addr}\nVerbindung entfernen? Google behält den Schlüssel.",
            "{addr}\n이 연결 정보를 삭제할까요? 키는 Google에 남습니다.";
            $($arg,)* addr = $addr,
        )
    };
    ("{addr}\nSwitch wallets in Manage wallets.", $addr:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "{addr}\nSwitch wallets in Manage wallets.",
            "{addr}\nCambia en Gestionar billeteras.",
            "{addr}\nChangez dans Gérer les portefeuilles.",
            "{addr}\n请在“管理钱包”中切换钱包。",
            "{addr}\n請在「管理錢包」中切換錢包。",
            "{addr}\n「ウォレットを管理」で切り替えてください。",
            "{addr}\nCambia wallet in Gestisci wallet.",
            "{addr}\n‘वॉलेट संभालें’ में वॉलेट बदलें।",
            "{addr}\nTroque de carteira em Gerenciar carteiras.",
            "{addr}\nWechsle die Wallet unter „Wallets verwalten“.",
            "{addr}\n지갑 관리에서 지갑을 전환하세요.";
            $($arg,)* addr = $addr,
        )
    };
    ("{addr}\nVerified. Switch signer and restart?", $addr:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "{addr}\nVerified. Switch signer and restart?",
            "{addr}\nVerificado. ¿Cambiar y reiniciar?",
            "{addr}\nVérifié. Changer et redémarrer ?",
            "{addr}\n已验证。切换签名工具并重启？",
            "{addr}\n已驗證。切換簽署工具並重新啟動？",
            "{addr}\n検証済みです。署名者を切り替えて再起動しますか？",
            "{addr}\nVerificato. Cambiare firmatario e riavviare?",
            "{addr}\nसत्यापित। हस्ताक्षरकर्ता बदलकर फिर शुरू करें?",
            "{addr}\nVerificado. Trocar assinador e reiniciar?",
            "{addr}\nGeprüft. Signaturdienst wechseln und neu starten?",
            "{addr}\n검증 완료. 서명 도구를 바꾸고 다시 시작할까요?";
            $($arg,)* addr = $addr,
        )
    };
    ("{diff}s ago", $diff:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "{diff}s ago",
            "hace {diff}s",
            "il y a {diff}s",
            "{diff} 秒前",
            "{diff} 秒前",
            "{diff}秒前",
            "{diff} s fa",
            "{diff} सेकंड पहले",
            "Há {diff} s",
            "Vor {diff} s",
            "{diff}초 전";
            $($arg,)* diff = $diff,
        )
    };
    ("{}m ago" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "{}m ago",
            "hace {}m",
            "il y a {}m",
            "{} 分钟前",
            "{} 分鐘前",
            "{}分前",
            "{} min fa",
            "{} मिनट पहले",
            "Há {} min",
            "Vor {} Min.",
            "{}분 전";
            $($arg,)*
        )
    };
    ("{}h ago" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "{}h ago",
            "hace {}h",
            "il y a {}h",
            "{} 小时前",
            "{} 小時前",
            "{}時間前",
            "{} h fa",
            "{} घंटे पहले",
            "Há {} h",
            "Vor {} Std.",
            "{}시간 전";
            $($arg,)*
        )
    };
    ("Cost + {}%" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Cost + {}%",
            "Coste + {}%",
            "Coût + {} %",
            "成本 + {}%",
            "成本 + {}%",
            "費用 + {}%",
            "Costo + {}%",
            "खर्च + {}%",
            "Custo + {}%",
            "Kosten + {}%",
            "비용 + {}%";
            $($arg,)*
        )
    };
    ("{} NEIRO fixed{}" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "{} NEIRO fixed{}",
            "{} NEIRO fijos{}",
            "{} NEIRO fixes{}",
            "{} NEIRO 固定价{}",
            "{} NEIRO 固定價{}",
            "{} NEIRO固定{}",
            "{} NEIRO fissi{}",
            "{} NEIRO तय{}",
            "{} NEIRO fixos{}",
            "{} NEIRO fest{}",
            "{} NEIRO 고정{}";
            $($arg,)*
        )
    };
    ("{} selected" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "{} selected",
            "{} elegidos",
            "{} choisis",
            "已选择 {} 项",
            "已選擇 {} 項",
            "{}件選択",
            "{} selezionati",
            "{} चुने",
            "{} selecionados",
            "{} ausgewählt",
            "{}개 선택됨";
            $($arg,)*
        )
    };
    ("{} per second" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "{} per second",
            "{} por segundo",
            "{} par seconde",
            "每秒 {}",
            "每秒 {}",
            "毎秒{}件",
            "{} al secondo",
            "{} प्रति सेकंड",
            "{} por segundo",
            "{} pro Sekunde",
            "초당 {}";
            $($arg,)*
        )
    };
    ("[y] Copy listing URL   {}" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "[y] Copy listing URL   {}",
            "[y] Copiar URL   {}",
            "[y] Copier l’URL   {}",
            "[y] 复制登记网址   {}",
            "[y] 複製登記網址   {}",
            "[y] 登録URLをコピー   {}",
            "[y] Copia URL registrazione   {}",
            "[y] लिस्टिंग URL कॉपी करें   {}",
            "[y] Copiar URL da listagem   {}",
            "[y] Eintrags-URL kopieren   {}",
            "[y] 등록 URL 복사   {}";
            $($arg,)*
        )
    };
    ("Use at most {places} decimal places", $places:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "Use at most {places} decimal places",
            "Máximo {places} decimales",
            "Maximum {places} décimales",
            "最多保留 {places} 位小数",
            "最多保留 {places} 位小數",
            "小数点以下{places}桁以内にしてください",
            "Usa al massimo {places} decimali",
            "दशमलव के बाद अधिकतम {places} अंक रखें",
            "Use no máximo {places} casas decimais",
            "Höchstens {places} Nachkommastellen verwenden",
            "소수점 이하 최대 {places}자리까지 사용하세요";
            $($arg,)* places = $places,
        )
    };
    ("{range}{} samples", $range:ident $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "{range}{} samples",
            "{range}{} muestras",
            "{range}{} mesures",
            "{range}{} 个样本",
            "{range}{} 個樣本",
            "{range}{}件の測定",
            "{range}{} campioni",
            "{range}{} नमूने",
            "{range}{} amostras",
            "{range}{} Messwerte",
            "{range}표본 {}개";
            $($arg,)* range = $range,
        )
    };
    ("{}–{} of {}" $(, $arg:expr)* $(,)?) => {
        localized_format!(
            "{}–{} of {}",
            "{}–{} de {}",
            "{}–{} sur {}",
            "第 {}–{} 项，共 {} 项",
            "第 {}–{} 項，共 {} 項",
            "{}～{} / 全{}件",
            "{}–{} di {}",
            "{}–{} / {}",
            "{}–{} de {}",
            "{}–{} von {}",
            "{}~{} / 총 {}개";
            $($arg,)*
        )
    };
}
