package dev.jackpilot.android.gallery

/** Invented texts, the same set in each language. */
class Samples(
    val title: String,
    val body: String,
    val mixed: String,
    val ready: String,
    val request: String,
    val read: String,
    val search: String,
    val searchDetail: String,
    val finding: String,
    val approved: String,
    val denied: String,
    val testRun: String,
    val longMessage: String,
    val placeholder: String,
    val typed: String,
    val typedLong: String,
    val offlinePlaceholder: String,
    val offline: String,
    val offlineLong: String,
    val scan: String,
    val longButton: String,
    val deny: String,
    val approve: String,
    val denyLong: String,
    val approveLong: String,
    val idle: String,
    val longDetail: String,
    val inCode: String,
    val onNetwork: String,
    val phoneKey: String,
    val question: String,
    val nameLabel: String,
    val nameHint: String,
    val nameError: String,
) {
    val sessionName = "login-fix"
    val longSessionName = "login-fix-with-a-name-that-goes-on-and-on-until-it-needs-a-second-line"
    val project = "shop-api"
    val otherProject = "notes-sync"
    val unbroken = "target/debug/deps/shop_api_integration_tests_waits_for_ready_signal_4f2a91c07bd3e865"
    val command = "cargo test --workspace"
    val longCommand = "cargo test --workspace --locked -- --test-threads=1 " +
        "login::waits_for_ready login::refuses_expired_tokens $unbroken"
}

val EnglishSamples = Samples(
    title = "Checking the Mac",
    body = "Run jack-pilot pair on your Mac, then scan the code.",
    mixed = "The branch is called поправка-вход and it’s ready.",
    ready = "Ready in shop-api.",
    request = "The login test is flaky. Find out why and fix it.",
    read = "Read",
    search = "Search",
    searchDetail = "for “sleep(”",
    finding = "Found it: the test waits a fixed 200 ms, which isn’t always enough.",
    approved = "You approved",
    denied = "You denied",
    testRun = "the test run",
    longMessage = "The change is ready. I haven’t run the tests, so check it before you merge. The " +
        "test now waits for the server’s ready signal instead of a fixed pause.",
    placeholder = "Message Jack",
    typed = "Fix the flaky login test",
    typedLong = "Fix the flaky login test, then run the whole suite twice and tell me which tests " +
        "are still slow.",
    offlinePlaceholder = "Offline. You can write when you’re back.",
    offline = "No connection. Trying again.",
    offlineLong = "No connection for 12 minutes. Jack carries on without you, and the phone " +
        "fetches what it missed when you’re back.",
    scan = "Scan code",
    longButton = "Remove this phone and forget its key on both sides",
    deny = "Deny",
    approve = "Approve",
    denyLong = "Deny and stop the session",
    approveLong = "Approve with your fingerprint",
    idle = "On your Mac, idle",
    longDetail = "On your Mac, waiting for your answer to a question since 14:07",
    inCode = "In the code",
    onNetwork = "On the network",
    phoneKey = "This phone’s key",
    question = "Run this on your Mac?",
    nameLabel = "Name",
    nameHint = "This name appears on your lock screen.",
    nameError = "the name is taken",
)

val BulgarianSamples = Samples(
    title = "Проверка на компютъра",
    body = "Изпълнете jack-pilot pair на компютъра и сканирайте кода.",
    mixed = "Клонът се казва login-fix и е готов: 214 теста минаха (cargo test).",
    ready = "Готов съм в shop-api.",
    request = "Тестът за вход ту минава, ту не. Намери защо и го поправи.",
    read = "Прочетен",
    search = "Търсене",
    searchDetail = "на „sleep(“",
    finding = "Намерих го: тестът чака точно 200 ms, а това невинаги стига.",
    approved = "Вие одобрихте",
    denied = "Вие отказахте",
    testRun = "пускането на тестовете",
    longMessage = "Промяната е готова. Не съм пускал тестовете, затова я проверете, преди да я " +
        "слеете. Сега тестът чака сигнала за готовност на сървъра вместо постоянна пауза.",
    placeholder = "Съобщение до Jack",
    typed = "Поправи теста за вход",
    typedLong = "Поправи теста за вход, после пусни всички тестове два пъти и ми кажи кои още " +
        "са бавни.",
    offlinePlaceholder = "Няма връзка. Ще можете да пишете, когато се възстанови.",
    offline = "Няма връзка. Нов опит.",
    offlineLong = "Няма връзка от 12 минути. Jack продължава без вас, а телефонът ще изтегли " +
        "пропуснатото, щом връзката се възстанови.",
    scan = "Сканиране на кода",
    longButton = "Премахване на телефона и забравяне на ключа му от двете страни",
    deny = "Отказ",
    approve = "Одобряване",
    denyLong = "Отказ и спиране на сесията",
    approveLong = "Одобряване с пръстов отпечатък",
    idle = "На компютъра, в изчакване",
    longDetail = "На компютъра, чака вашия отговор на въпрос от 14:07 ч.",
    inCode = "В кода",
    onNetwork = "В мрежата",
    phoneKey = "Ключът на този телефон",
    question = "Да се изпълни ли това на компютъра?",
    nameLabel = "Име",
    nameHint = "Това име се вижда на заключения екран.",
    nameError = "името е заето",
)
