//! Realistic German master data: people, places with coordinates, WZ 2008 branches.

pub struct Place {
    pub town: &'static str,
    pub district: &'static str,
    pub lat: f64,
    pub lng: f64,
    /// Rough population in thousands: larger towns host more companies.
    pub weight: f64,
}

macro_rules! place {
    ($t:expr, $d:expr, $lat:expr, $lng:expr, $w:expr) => {
        Place { town: $t, district: $d, lat: $lat, lng: $lng, weight: $w }
    };
}

pub const PLACES: &[Place] = &[
    // Märkhofener Land
    place!("Lüdenbracht", "ML", 51.2195, -12.3727, 72.0),
    place!("Isenrath", "ML", 51.3759, -12.3050, 92.0),
    place!("Melsor", "ML", 51.4433, -12.2083, 52.0),
    place!("Altrup", "ML", 51.2986, -12.3269, 16.0),
    place!("Plettenhorn", "ML", 51.2097, -12.1286, 25.0),
    place!("Werdolm", "ML", 51.2589, -12.2400, 17.0),
    place!("Meinerstedde", "ML", 51.1066, -12.3597, 20.0),
    place!("Halwor", "ML", 51.1869, -12.5003, 16.0),
    place!("Kiesand", "ML", 51.1350, -12.4094, 16.0),
    place!("Hemol", "ML", 51.3856, -12.2300, 34.0),
    place!("Balmo", "ML", 51.3314, -12.1353, 11.0),
    place!("Neuenwald", "ML", 51.2833, -12.2167, 12.0),
    place!("Schalkbrühle", "ML", 51.2394, -12.4767, 10.0),
    place!("Herbrunde", "ML", 51.1786, -12.2569, 7.0),
    place!("Nachrand-Wiblingholme", "ML", 51.3167, -12.3833, 6.0),
    // Kreis Olda
    place!("Olda", "OQ", 51.0289, -12.1486, 25.0),
    place!("Atterholm", "OQ", 51.1264, -12.0975, 24.0),
    place!("Lennemoorn", "OQ", 51.1236, -11.9319, 25.0),
    place!("Finnenbrok", "OQ", 51.1683, -12.0308, 17.0),
    place!("Drolsmoore", "OQ", 51.0236, -12.2269, 12.0),
    place!("Wenrup", "OQ", 50.9667, -12.1333, 19.0),
    place!("Kirchholden", "OQ", 51.0886, -11.9103, 11.0),
    // Hochwaldheidekreis
    place!("Mesbrink", "HTQ", 51.3500, -11.7167, 29.0),
    place!("Arnwalde", "HTQ", 51.3967, -11.9356, 73.0),
    place!("Sunholt", "HTQ", 51.3283, -12.0000, 27.0),
    place!("Brimor", "HTQ", 51.3956, -11.4322, 25.0),
    place!("Schmalbrinken", "HTQ", 51.1544, -11.7133, 25.0),
    place!("Wintermoor", "HTQ", 51.1953, -11.4703, 12.0),
    place!("Marswald", "HTQ", 51.4592, -11.1497, 19.0),
    place!("Olsmark", "HTQ", 51.3561, -11.5111, 14.0),
    place!("Bestorf", "HTQ", 51.3608, -11.5989, 10.0),
    place!("Medeholt", "HTQ", 51.1975, -11.2933, 8.0),
    place!("Esmund", "HTQ", 51.2536, -11.8306, 9.0),
    // Kreis Soret
    place!("Soret", "SP", 51.5711, -11.8908, 48.0),
    place!("Lippwalde", "SP", 51.6739, -11.6553, 68.0),
    place!("Wero", "SP", 51.5506, -12.0864, 31.0),
    place!("Warholde", "SP", 51.4436, -11.6511, 25.0),
    place!("Gesmar", "SP", 51.6403, -11.4894, 21.0),
    place!("Erwolde", "SP", 51.6131, -11.6617, 16.0),
    place!("Rüwald", "SP", 51.4933, -11.5153, 11.0),
    place!("Enro", "SP", 51.5000, -12.0333, 12.0),
    place!("Bad Sassenholm", "SP", 51.5833, -11.8333, 12.0),
    // Kreis Siegal-Wittgenbrink
    place!("Siegal", "SJ", 50.8748, -11.9757, 102.0),
    place!("Kreuzmor", "SJ", 50.9667, -12.0117, 31.0),
    place!("Netmold", "SJ", 50.9147, -11.9000, 23.0),
    place!("Hilchenholt", "SJ", 50.9983, -11.8897, 15.0),
    place!("Freudenmoor", "SJ", 50.8986, -12.1331, 18.0),
    place!("Bad Berlinger", "SJ", 51.0528, -11.6083, 19.0),
    place!("Bad Laasmor", "SJ", 50.9303, -11.5833, 14.0),
    place!("Burholt", "SJ", 50.7447, -11.9139, 15.0),
    place!("Neunholdern", "SJ", 50.7978, -11.9997, 13.0),
    place!("Wilnsbrok", "SJ", 50.8167, -11.9000, 20.0),
    place!("Erndtebrühl", "SJ", 50.9917, -11.7417, 7.0),
    // Habel, Ennepe-Rohm-Kreis
    place!("Habel", "HB", 51.3671, -12.5367, 189.0),
    place!("Schwemo", "EQ", 51.2867, -12.7067, 28.0),
    place!("Ennepemor", "EQ", 51.3000, -12.6333, 30.0),
    place!("Gevelsmoor", "EQ", 51.3186, -12.6611, 31.0),
    place!("Hattholde", "EQ", 51.3994, -12.8142, 54.0),
    place!("Witmar", "EQ", 51.4436, -12.6472, 96.0),
    place!("Wetter (Rohm)", "EQ", 51.3881, -12.6050, 27.0),
    place!("Herbholt", "EQ", 51.4000, -12.5667, 22.0),
    place!("Sprockhövde", "EQ", 51.3667, -12.7500, 25.0),
    place!("Breckermoor", "EQ", 51.2589, -12.5314, 9.0),
    // Kreis Unro
    place!("Unro", "UQ", 51.5347, -12.3111, 58.0),
    place!("Schwerbo", "UQ", 51.4458, -12.4347, 46.0),
    place!("Kamor", "UQ", 51.5917, -12.3347, 43.0),
    place!("Fröndenmoor", "UQ", 51.4717, -12.2344, 21.0),
    place!("Holzwickmor", "UQ", 51.5000, -12.3833, 17.0),
    place!("Bömar", "UQ", 51.6000, -12.2333, 18.0),
    place!("Werto", "UQ", 51.6667, -12.3667, 30.0),
    place!("Selo", "UQ", 51.6969, -12.5231, 26.0),
    place!("Lümar", "UQ", 51.6167, -12.4833, 86.0),
    // Ostwestheide-Lisme
    place!("Bielwalde", "BQ", 52.0302, -11.4675, 334.0),
    place!("Gütermark", "GQ", 51.9069, -11.6214, 101.0),
    place!("Rhena-Wiedenmühle", "GQ", 51.8417, -11.7000, 49.0),
    place!("Vero", "GQ", 51.8833, -11.4833, 26.0),
    place!("Harsemoorde", "GQ", 51.9622, -11.7703, 25.0),
    place!("Halwe (Wesma.)", "GQ", 52.0600, -11.6400, 22.0),
    place!("Steinbrink", "GQ", 52.0167, -11.5833, 21.0),
    place!("Padermoor", "PQ", 51.7189, -11.2425, 152.0),
    place!("Delmühle", "PQ", 51.7667, -11.4333, 32.0),
    place!("Bürol", "PQ", 51.5500, -11.4333, 22.0),
    place!("Detmarn", "LQP", 51.9378, -11.1167, 74.0),
    place!("Lemro", "LQP", 52.0281, -11.0986, 41.0),
    place!("Bad Salzumoor", "LQP", 52.0867, -11.2494, 54.0),
    place!("Laro", "LQP", 51.9889, -11.2081, 35.0),
    place!("Blommoor", "LQP", 51.9431, -10.9103, 15.0),
    place!("Herbold", "HG", 52.1146, -11.3266, 67.0),
    place!("Bünor", "HG", 52.2000, -11.4167, 45.0),
    place!("Lömar", "HG", 52.1964, -11.2861, 40.0),
    place!("Minrup", "MJ", 52.2894, -11.0830, 82.0),
    place!("Bad Oeynholmen", "MJ", 52.2050, -11.1978, 49.0),
    place!("Espelmoor", "MJ", 52.3772, -11.3672, 25.0),
    place!("Lübbmoor", "MJ", 52.3081, -11.3769, 26.0),
    place!("Hömarn", "HY", 51.7747, -10.6186, 29.0),
    place!("Brarum", "HY", 51.7167, -10.8167, 16.0),
    place!("Steinmoor", "HY", 51.8658, -10.9056, 13.0),
];

pub struct Branch {
    pub code: &'static str,
    pub title: &'static str,
    /// Trade words that go into company names.
    pub stems: &'static [&'static str],
    /// Sentences that describe what such a company does.
    pub phrases: &'static [&'static str],
    /// Share of the regional economy (metalworking dominates Südwestheide).
    pub weight: f64,
}

pub const BRANCHES: &[Branch] = &[
    Branch { code: "24.10", title: "Erzeugung von Roheisen, Stahl und Ferrolegierungen", stems: &["Stahl", "Stahlwerk", "Edelstahl"], phrases: &["Stahlhandel und Zuschnitt nach Maß", "Blankstahl und Edelstahl ab Lager", "Brennschneiden und Sägen von Stahl"], weight: 2.0 },
    Branch { code: "24.51", title: "Eisengießereien", stems: &["Gießerei", "Eisenguss", "Graugießerei"], phrases: &["Grauguss und Sphäroguss für den Maschinenbau", "Handformguss bis 5 Tonnen Stückgewicht", "Gussteile mit mechanischer Bearbeitung"], weight: 2.5 },
    Branch { code: "24.52", title: "Stahlgießereien", stems: &["Stahlguss", "Gießerei"], phrases: &["Stahlguss für Armaturen und Pumpen", "Feinguss im Wachsausschmelzverfahren"], weight: 1.0 },
    Branch { code: "24.53", title: "Leichtmetallgießereien", stems: &["Druckguss", "Aluguss", "Leichtmetallguss"], phrases: &["Aluminium-Druckguss für die Automobilindustrie", "Zinkdruckguss mit Oberflächenveredelung"], weight: 1.5 },
    Branch { code: "25.11", title: "Herstellung von Metallkonstruktionen", stems: &["Metallbau", "Stahlbau", "Blechtechnik"], phrases: &["Blechbearbeitung und Laserschneiden", "Stahlkonstruktionen, Treppen und Geländer", "Schweißbaugruppen nach Zeichnung"], weight: 6.0 },
    Branch { code: "25.50", title: "Herstellung von Schmiede-, Press-, Zieh- und Stanzteilen, gewalzten Ringen und pulvermetallurgischen Erzeugnissen", stems: &["Stanztechnik", "Umformtechnik", "Schmiede", "Gesenkschmiede"], phrases: &["Stanz- und Biegeteile in Großserie", "Gesenkschmiedeteile aus Stahl und Messing", "Tiefziehteile für die Elektroindustrie"], weight: 5.0 },
    Branch { code: "25.61", title: "Oberflächenveredlung und Wärmebehandlung", stems: &["Härterei", "Galvanik", "Oberflächentechnik", "Pulverbeschichtung"], phrases: &["Härten, Vergüten und Nitrieren", "Galvanisch verzinken und passivieren", "Pulverbeschichtung bis 6 Meter Teilelänge"], weight: 3.0 },
    Branch { code: "25.62", title: "Mechanik a. n. g.", stems: &["Drehteile", "Präzisionsmechanik", "CNC-Fertigung", "Zerspanungstechnik", "Fräsen"], phrases: &["Simultanfräsen und Drehen nach Zeichnung", "CNC-Drehteile von Ø 2 bis 300 mm", "Lohnfertigung von Präzisionsteilen in Klein- und Großserie"], weight: 9.0 },
    Branch { code: "25.73", title: "Herstellung von Werkzeugen", stems: &["Werkzeugbau", "Werkzeug", "Formenbau"], phrases: &["Stanzwerkzeuge und Vorrichtungen", "Spritzgießformen für technische Kunststoffteile", "Folgeverbundwerkzeuge bis 3 Meter"], weight: 5.0 },
    Branch { code: "25.93", title: "Herstellung von Drahtwaren, Ketten und Federn", stems: &["Federnwerk", "Drahtwaren", "Drahtbiegetechnik", "Kettenfabrik"], phrases: &["Druck-, Zug- und Schenkelfedern", "Drahtbiegeteile aus Federstahl", "Rundstahlketten für Hebetechnik"], weight: 3.0 },
    Branch { code: "25.94", title: "Herstellung von Schrauben und Nieten", stems: &["Schraubenfabrik", "Verbindungstechnik", "Schraubenwerk"], phrases: &["Kaltfließgepresste Schrauben nach DIN und Zeichnung", "Sonderschrauben und Niete in Edelstahl"], weight: 2.0 },
    Branch { code: "22.29", title: "Herstellung von sonstigen Kunststoffwaren", stems: &["Kunststofftechnik", "Kunststoffverarbeitung", "Spritzguss"], phrases: &["Spritzguss von technischen Kunststoffteilen", "Zweikomponenten-Spritzguss und Montage"], weight: 3.5 },
    Branch { code: "27.12", title: "Herstellung von Elektrizitätsverteilungs- und -schalteinrichtungen", stems: &["Schaltanlagenbau", "Elektrotechnik"], phrases: &["Schaltschränke und Steuerungen nach Kundenwunsch", "Niederspannungsverteilungen bis 6300 A"], weight: 2.0 },
    Branch { code: "27.40", title: "Herstellung von elektrischen Lampen und Leuchten", stems: &["Leuchten", "Lichttechnik"], phrases: &["Leuchten für Industrie und Büro", "LED-Lichtlösungen für Hallen"], weight: 1.5 },
    Branch { code: "28.14", title: "Herstellung von Armaturen a. n. g.", stems: &["Armaturen", "Armaturenwerk", "Ventiltechnik"], phrases: &["Armaturen für Gas und Wasser", "Kugelhähne und Absperrklappen"], weight: 2.0 },
    Branch { code: "28.15", title: "Herstellung von Lagern, Getrieben, Zahnrädern und Antriebselementen", stems: &["Antriebstechnik", "Getriebebau", "Zahnradfabrik"], phrases: &["Zahnräder und Getriebe nach Maß", "Antriebselemente für den Sondermaschinenbau"], weight: 2.0 },
    Branch { code: "28.22", title: "Herstellung von Hebezeugen und Fördermitteln", stems: &["Fördertechnik", "Hebetechnik", "Kranbau"], phrases: &["Krananlagen und Hebezeuge", "Fördertechnik für die Intralogistik"], weight: 1.5 },
    Branch { code: "28.41", title: "Herstellung von Werkzeugmaschinen für die Metallbearbeitung", stems: &["Maschinenbau", "Werkzeugmaschinen", "Fräsen"], phrases: &["Werkzeugmaschinen für die Metallbearbeitung", "Sondermaschinen für das Zerspanen", "Retrofit von Fräs- und Drehmaschinen"], weight: 2.5 },
    Branch { code: "28.99", title: "Herstellung von Maschinen für sonstige bestimmte Wirtschaftszweige a. n. g.", stems: &["Sondermaschinenbau", "Anlagenbau", "Automation"], phrases: &["Automatisierte Montageanlagen", "Prüfstände und Sondermaschinen"], weight: 3.0 },
    Branch { code: "29.32", title: "Herstellung von sonstigen Teilen und sonstigem Zubehör für Kraftwagen", stems: &["Automotive", "Fahrzeugteile"], phrases: &["Zulieferer der Automobilindustrie", "Baugruppen für Sitz- und Schließsysteme"], weight: 2.5 },
    Branch { code: "33.12", title: "Reparatur von Maschinen", stems: &["Maschinenservice", "Industrieservice", "Instandhaltung"], phrases: &["Reparatur und Wartung von Werkzeugmaschinen", "Industriemontagen und Instandhaltung"], weight: 2.0 },
    Branch { code: "43.21", title: "Elektroinstallation", stems: &["Elektro", "Elektrotechnik", "Elektroinstallation"], phrases: &["Elektroinstallation für Gewerbe und Privat", "Photovoltaik und Ladesäulen"], weight: 5.0 },
    Branch { code: "43.22", title: "Gas-, Wasser-, Heizungs- sowie Lüftungs- und Klimainstallation", stems: &["Haustechnik", "Heizung und Sanitär", "Bad und Heizung"], phrases: &["Heizung, Sanitär und Wärmepumpen", "Badsanierung aus einer Hand"], weight: 5.0 },
    Branch { code: "43.91", title: "Dachdeckerei und Zimmerei", stems: &["Bedachungen", "Dachdeckerei", "Holzbau"], phrases: &["Dachsanierung und Fassaden", "Zimmerei und Holzrahmenbau"], weight: 3.0 },
    Branch { code: "45.20", title: "Instandhaltung und Reparatur von Kraftwagen", stems: &["Autoservice", "Kfz-Technik", "Autohaus"], phrases: &["Kfz-Meisterbetrieb für alle Marken", "Reifenservice und Hauptuntersuchung"], weight: 4.0 },
    Branch { code: "46.69", title: "Großhandel mit sonstigen Maschinen und Ausrüstungen", stems: &["Industriebedarf", "Technischer Handel"], phrases: &["Technischer Handel für Industriebedarf", "Werkzeuge, Arbeitsschutz und Betriebsausstattung"], weight: 3.0 },
    Branch { code: "49.41", title: "Güterbeförderung im Straßenverkehr", stems: &["Logistik", "Spedition", "Transporte"], phrases: &["Nah- und Fernverkehr mit eigenem Fuhrpark", "Lagerlogistik und Kontraktlogistik"], weight: 4.0 },
    Branch { code: "62.01", title: "Programmierungstätigkeiten", stems: &["Software", "IT-Systeme", "Digital"], phrases: &["Individualsoftware für den Mittelstand", "ERP-Anbindung und Webentwicklung"], weight: 3.0 },
    Branch { code: "69.20", title: "Wirtschaftsprüfung und Steuerberatung; Buchführung", stems: &["Steuerberatung", "Treuhand"], phrases: &["Steuerberatung für Unternehmen und Privatpersonen", "Lohnbuchhaltung und Jahresabschluss"], weight: 3.0 },
    Branch { code: "71.12", title: "Ingenieurbüros", stems: &["Ingenieurbüro", "Konstruktion", "Planung"], phrases: &["Konstruktion und Berechnung im Maschinenbau", "Tragwerksplanung und Bauleitung"], weight: 3.0 },
    Branch { code: "10.71", title: "Herstellung von Backwaren (ohne Dauerbackwaren)", stems: &["Bäckerei", "Backstube"], phrases: &["Handwerksbäckerei mit eigenen Filialen", "Brot und Brötchen aus Natursauerteig"], weight: 2.0 },
    Branch { code: "16.23", title: "Herstellung von sonstigen Konstruktionsteilen, Fertigbauteilen, Ausbauelementen und Fertigteilbauten aus Holz", stems: &["Holzbau", "Fensterbau", "Treppenbau"], phrases: &["Fenster und Haustüren aus Holz", "Holztreppen nach Maß"], weight: 1.5 },
    Branch { code: "31.01", title: "Herstellung von Büro- und Ladenmöbeln", stems: &["Möbelwerkstätten", "Ladenbau", "Objekteinrichtung"], phrases: &["Ladenbau und Objekteinrichtung", "Büromöbel aus eigener Fertigung"], weight: 1.5 },
];

pub const LAST_NAMES: &[&str] = &[
    "Müller", "Schmidt", "Schneider", "Fischer", "Weber", "Meyer", "Wagner", "Becker", "Schulz", "Hoffmann",
    "Schäfer", "Koch", "Bauer", "Richter", "Klein", "Wolf", "Schröder", "Neumann", "Schwarz", "Zimmermann",
    "Braun", "Krüger", "Hofmann", "Hartmann", "Lange", "Schmitt", "Werner", "Schmitz", "Krause", "Meier",
    "Lehmann", "Schmid", "Schulze", "Maier", "Köhler", "Herrmann", "König", "Walter", "Mayer", "Huber",
    "Kaiser", "Fuchs", "Peters", "Lang", "Scholz", "Möller", "Weiß", "Jung", "Hahn", "Schubert",
    "Vogel", "Friedrich", "Keller", "Günther", "Frank", "Berger", "Winkler", "Roth", "Beck", "Lorenz",
    "Baumann", "Franke", "Albrecht", "Schuster", "Simon", "Ludwig", "Böhm", "Winter", "Kraus", "Martin",
    "Schumacher", "Krämer", "Vogt", "Stein", "Jäger", "Otto", "Sommer", "Groß", "Seidel", "Heinrich",
    "Brandt", "Haas", "Schreiber", "Graf", "Schulte", "Dietrich", "Ziegler", "Kuhn", "Kühn", "Pohl",
    "Engel", "Horn", "Busch", "Bergmann", "Thomas", "Voigt", "Sauer", "Arnold", "Wolff", "Pfeiffer",
    "Göbel", "Hüsken", "Kötter", "Brüggemann", "Plümer", "Söhnchen", "Höffken", "Rüsche", "Grünewald", "Dörr",
    "Öztürk", "Yılmaz", "Kaya", "Nowak", "Kowalski", "Wiśniewski", "Popović", "Strauß", "Weißenfels", "Löhr",
];

pub const FIRST_NAMES: &[&str] = &[
    "Jürgen", "Jörg", "Björn", "Sören", "Günter", "Hans-Peter", "Klaus", "Michael", "Thomas", "Andreas",
    "Stefan", "Frank", "Markus", "Christian", "Martin", "Sebastian", "Jan", "Tobias", "Lukas", "Jonas",
    "Felix", "Maximilian", "Niklas", "Leon", "Paul", "Ümit", "Mehmet", "Ali", "Dariusz", "Goran",
    "Ursula", "Bärbel", "Käthe", "Jutta", "Sabine", "Petra", "Andrea", "Claudia", "Susanne", "Monika",
    "Julia", "Katharina", "Laura", "Anna", "Lea", "Lena", "Sophie", "Marie", "Hannah", "Jana",
    "Özlem", "Ayşe", "Zeynep", "Agnieszka", "Małgorzata", "Renée", "Chloé", "Anaïs", "Gülşen", "Elif",
];

pub const MAIL_DOMAINS: &[&str] = &[
    "web.de", "gmx.de", "t-online.de", "gmail.com", "posteo.de", "outlook.de", "freenet.de", "mailbox.org",
];

pub const LEGAL_FORMS: &[(&str, f64)] = &[
    ("GmbH", 50.0),
    ("GmbH & Co. KG", 25.0),
    ("KG", 6.0),
    ("e.K.", 8.0),
    ("OHG", 3.0),
    ("AG", 2.0),
    ("UG (haftungsbeschränkt)", 6.0),
];

/// German letters as ASCII, the way a slug or a mailbox spells them.
pub fn transliterate(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            'ä' => out.push_str("ae"),
            'ö' => out.push_str("oe"),
            'ü' => out.push_str("ue"),
            'Ä' => out.push_str("Ae"),
            'Ö' => out.push_str("Oe"),
            'Ü' => out.push_str("Ue"),
            'ß' => out.push_str("ss"),
            'ı' => out.push('i'),
            'ş' | 'ś' => out.push('s'),
            'ł' => out.push('l'),
            'ć' => out.push('c'),
            'é' | 'è' => out.push('e'),
            'ï' => out.push('i'),
            _ => out.push(c),
        }
    }
    out
}

pub fn slugify(s: &str) -> String {
    let t = transliterate(&s.to_lowercase());
    let mut out = String::new();
    let mut dash = false;
    for c in t.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_folds_umlauts_and_punctuation() {
        assert_eq!(slugify("Schäfer Präzisionsmechanik GmbH & Co. KG"), "schaefer-praezisionsmechanik-gmbh-co-kg");
        assert_eq!(slugify("Weiß Öztürk"), "weiss-oeztuerk");
    }

    #[test]
    fn every_place_lies_in_the_region() {
        for p in PLACES {
            assert!(p.lat > 50.6 && p.lat < 52.6, "{}", p.town);
            assert!(p.lng > -13.1 && p.lng < -10.5, "{}", p.town);
        }
    }
}
