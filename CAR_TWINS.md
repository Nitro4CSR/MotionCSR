# Cars with identical performance

Many cars exist several times in the CSR2 data: Reward and Recycled copies, Elite, Gold, VIP and
event editions, platform variants. Some of them differ only in their name and in things the race
never uses (sound, livery, number plate, showroom and unlock flags, list-only labels such as
manufacturer, drive type label or advertised bhp). Such cars are *twins*: they race
bit-identically for every build, fusion loadout, tune, launch and shift input, frame rate and track
condition, and they have the same build domain (stages, fusion slots, PP and E.C. tables).

The optimizer keys its result cache by the car's **performance fingerprint**, so a run computed
for one twin is a cached result for all of its twins: the stored result is replayed exactly on the
requesting car and returned under that car's name. See *Cars with identical performance* in
[USAGE.md](USAGE.md) for what the fingerprint covers.

The list below is the CSR2 **6.9.2** data (fallback 6.9.81 = OTA_1 of 6.9.0, data selection
*Current + Fallback*), generated on 2026-12-22 with `optimize.exe --twins`. It changes with game
updates; run the command for the current data. **77 groups, 168 cars.**

**New since 6.9.0** (2026-12-22): of the 19 cars added since the 6.9.0 list, four are twins of an
older car (rows marked *new*; the older car is listed first):

| Older car | New twin |
|---|---|
| Lamborghini Fenomeno (`Lamborghini_Fenomeno_2026`) | Lamborghini Fenomeno Roadster (`Lamborghini_FenomenoRReward_2027`) |
| Nilu27 NILU (`Nilu27_NILU_2025`) | Nilu27 NILU SUMAC RED (`Nilu27_NILUSUMAC_2025`) |
| Porsche 911 GT2 RS Clubsport (`Porsche_911GT2RSClubSport_2019`) | Porsche 911 Flachbau RS (991.2) (`Porsche_911FlachbauRS_2026`) |
| Porsche 911 GT3 Weissach Package (992.2) (`Porsche_911GT39922_2025`) | Porsche 911 GT3 S/C (992.2) (`Porsche_911GT3SCReward_2027`) |

The other 15 new cars (Audi RS 5 Avant (Reward Recycled), Audi RS 5 Avant (Reward), Reyes' Chevrolet
Corvette Grand Sport, Hot Wheels™ Chevrolet Custom El Camino, Weaver Customs Chevrolet Pick-Up 3100
'The One', Dodge Charger Super Bee, Hot Wheels™ Ford Mustang GT, Hot Wheels™ Bone Shaker™, Hot
Wheels™ Deora II™, Hot Wheels™ Twin Mill™, Lamborghini Fenomeno Roadster (Reward Recycled),
Lamborghini Gallardo LP 570-4 Superleggera, Maserati GranTurismo Trofeo (Reward Recycled), Maserati
GranTurismo Trofeo (Reward), Porsche 911 GT3 S/C (992.2) (Reward Recycled)) have no twin. The 73
groups of the 6.9.0 list are unchanged.

Not twins: cars that share the car file but not the fusion parts, the fusion profile or the
tuning weights (for example most Reward / Recycled pairs outside this list). They race the same
stock and without fusions, but differ once fusions are fitted or a PP limit applies, so they do
not share results.

Verification (2026-11-13, 6.9.0 data): every member of every group replayed on 11 setups
(stock and fully upgraded on 1/4 mile, 1/2 mile, 0-60, 0-100 and 1/4 mile speed trap, plus 60 FPS
manual launch): 803 comparisons, every answer identical including the complete race trace.
The four new groups (2026-12-22, 6.9.2 data): both cars of each group searched uncached on 1/4
mile, 1/2 mile, 0-60, 0-100, 1/4 mile with a 60 FPS manual launch and 1/4 mile stock: 24
comparisons, every result identical apart from the car's key.

| # | Car | Tier | Cars | Keys |
|---:|---|:-:|---:|---|
| 1 | Apollo Intensa Emozione / Apollo Intensa Emozione 'Orange Dragon' | T5 | 2 | `Apollo_IntensaEmozioneOrangeDragon_2019`<br>`Apollo_IntensaEmozione_2019` |
| 2 | Aston Martin V12 Vantage / Aston Martin V12 Vantage Roadster | T5 | 2 | `AstonMartin_V12VantageRReward_2023`<br>`AstonMartin_V12Vantage_2023` |
| 3 | Aston Martin Valiant / Aston Martin Valour | T5 | 3 | `AstonMartin_Valiant_2025`<br>`AstonMartin_ValourReward_2024`<br>`AstonMartin_Valour_2024` |
| 4 | Aston Martin Valkyrie 'Spirit - Designer Specification' / Aston Martin Valkyrie Spider | T5 | 2 | `AstonMartin_ValkyrieSpider_2022`<br>`AstonMartin_ValkyrieSpirit_2020` |
| 5 | Aston Martin Valkyrie 'Track Pack' | T5 | 2 | `AstonMartin_ValkyrieTrackPackAMR_2020`<br>`AstonMartin_ValkyrieTrackPack_2020` |
| 6 | Audi R8 V10 Decennium / Audi R8 green hell edition | T5 | 2 | `Audi_R8V10Decennium_2019`<br>`Audi_R8V10GreenHell_2020` |
| 7 | 2021 BMW M4 Competition / 2022 BMW M3 Touring Competition | T3 | 2 | `BMW_M3TouringRewardRecycled_2022`<br>`BMW_M4CoupeRewardRecycled_2021` |
| 8 | 2021 BMW M4 Competition / 2022 BMW M3 Touring Competition | T3 | 2 | `BMW_M3TouringReward_2022`<br>`BMW_M4CoupeReward_2021` |
| 9 | 2024 BMW M5 Sedan / BMW M5 Touring | T5 | 2 | `BMW_M5G99Touring_2024`<br>`BMW_M5SedanReward_2024` |
| 10 | 2019 BMW M8 Competition Coupé / 2020 BMW M8 Competition Pride Convertible | T5 | 2 | `BMW_M8Competition_2020`<br>`BMW_M8ConvertiblePride_2021` |
| 11 | Bentley Continental GT3 / Bentley Continental GT3 Pikes Peak Race Car | T5 | 2 | `Bentley_ContinentalGT3PikesPeak_2021`<br>`Bentley_ContinentalGT3RaceCar_2020` |
| 12 | Bentley Supersports / Bentley Supersports #199 | T5 | 2 | `Bentley_ContinentalGTEVO_2026`<br>`Bentley_SupersportsReward_2026` |
| 13 | Brabham BT62 / Brabham BT62 "Goodyear Edition" / Brabham BT62R | T5 | 3 | `Brabham_BT62Evo_2019`<br>`Brabham_BT62RReward_2020`<br>`Brabham_BT62_2019` |
| 14 | Bugatti Atlantic Concept / Bugatti La Voiture Noire | T5 | 3 | `Bugatti_AtlanticConceptReward_2015`<br>`Bugatti_AtlanticConcept_2015`<br>`Bugatti_LaVoitureNoire_2019` |
| 15 | Bugatti Chiron Pur Sport / Bugatti Chiron Pur Sport Edition GP | T5 | 2 | `Bugatti_ChironPurSportEditionGP_2022`<br>`Bugatti_ChironRLB_2020` |
| 16 | Bugatti Veyron "Ettore Bugatti" / Bugatti Veyron "Jean Bugatti" | T5 | 2 | `Bugatti_VeyronGrandSportVitesseAndroid_2012`<br>`Bugatti_VeyronGrandSportVitesseiOS_2012` |
| 17 | Bugatti W16 Mistral / Bugatti W16 Mistral "World Record Edition" | T5 | 3 | `Bugatti_W16MistralReward_2023`<br>`Bugatti_W16MistralWRE_2024`<br>`Bugatti_W16Mistral_2023` |
| 18 | Bugatti Bolide | T5 | 2 | `Bugatti_X16Gold_2024`<br>`Bugatti_X16_2024` |
| 19 | Dom Toretto’s Buick Grand National / Roadster Shops Buick Grand National | T5 | 2 | `Buick_GrandNationalF4_1987`<br>`Buick_RoadstershopGrandNational_1987` |
| 20 | Chevrolet C10 Classic Cars Studio "Tiffany" | T5 | 2 | `Chevrolet_C10RewardVIP_2016`<br>`Chevrolet_C10Reward_2016` |
| 21 | Chevrolet Corvette ZR1 | T5 | 2 | `Chevrolet_CorvetteC8ZR1SS_2024`<br>`Chevrolet_CorvetteC8ZR1_2024` |
| 22 | Chevrolet Camaro ZL1 1LE NASCAR® / ForeverLawn Zero Chevrolet Camaro ZL1 1LE NASCAR® | T5 | 2 | `Chevrolet_NASCARCamaroZL1JE_2020`<br>`Chevrolet_NASCARCamaroZL1_2020` |
| 23 | Czinger 21C / Czinger 21C HDF Blackbird Edition | T5 | 2 | `Czinger_21CBlackbird_2024`<br>`Czinger_21C_2021` |
| 24 | Dallara EXP / Dallara Stradale | T5 | 3 | `Dallara_EXP_2021`<br>`Dallara_StradaleReward_2019`<br>`Dallara_Stradale_2019` |
| 25 | Dodge Charger Daytona 'Demon' 1970 | T5 | 2 | `Dodge_ChargerDaytonaHalloween_1970`<br>`Dodge_ChargerDaytona_1970` |
| 26 | Ferrari 296 Speciale / Ferrari 296 Speciale A | T5 | 2 | `Ferrari_296SpecialeA_2026`<br>`Ferrari_296SpecialeReward_2026` |
| 27 | Ferrari SF90 Stradale Assetto Fiorano | T5 | 2 | `Ferrari_SF90StradaleAssettoFioranoF175_2021`<br>`Ferrari_SF90StradaleAssettoFiorano_2021` |
| 28 | Ferrari SF90 XX Spider / Ferrari SF90 XX Stradale | T5 | 2 | `Ferrari_SF90XXSpiderReward_2024`<br>`Ferrari_SF90XXStradale_2024` |
| 29 | 2019 Ford GT "Heritage Edition" / 2021 Ford GT "Heritage Edition" | T5 | 2 | `Ford_GTDaytonaHeritageEdition_2021`<br>`Ford_GTHeritageEdition_2017` |
| 30 | Ford Mustang RTR Hoonicorn V1 / Ford Mustang RTR Hoonicorn V2 | T5 | 2 | `Ford_MustangGTHoonicornV1_1965`<br>`Ford_MustangGTHoonicornV2_1965` |
| 31 | Ringbrothers Ford Mustang Mach 1 'Kingpin' / Ringbrothers Ford Mustang Mach 1 'Patriarc' | T5 | 2 | `Ford_RingbrothersMustangMach1_1969`<br>`Ford_RingbrothersMustang_1969` |
| 32 | Italdesign Zerouno / Italdesign Zerouno Duerta | T5 | 2 | `Italdesign_ZerounoDuerta_2018`<br>`Italdesign_ZerounoReward_2017` |
| 33 | Kimera EVO37 | T5 | 2 | `Kimera_EVO37Gold_2022`<br>`Kimera_EVO37_2022` |
| 34 | Koenigsegg Jesko | T5 | 2 | `Koenigsegg_JeskoRoofless_2020`<br>`Koenigsegg_Jesko_2020` |
| 35 | Koenigsegg Regera "CSR Edition" / Koenigsegg Regera "CSR Edition" Ghost Package | T5 | 2 | `Koenigsegg_RegeraHalloween_2016`<br>`Koenigsegg_RegeraReward_2016` |
| 36 | Lamborghini Auténtica / Lamborghini Invencible | T5 | 2 | `Lamborghini_Autentica_2023`<br>`Lamborghini_Invencible_2023` |
| 37 | Lamborghini Centenario Roadster | T5 | 2 | `Lamborghini_CentenarioRoadsterAndroid_2017`<br>`Lamborghini_CentenarioRoadsteriOS_2017` |
| 38 | Lamborghini Essenza SCV12 / Lamborghini Essenza SCV12 ‘Bianco Asopo’ | T5 | 2 | `Lamborghini_EssenzaSCV12Monterey_2021`<br>`Lamborghini_EssenzaSCV12_2021` |
| 39 | Lamborghini Fenomeno / Lamborghini Fenomeno Roadster · *new* | T5 | 2 | `Lamborghini_Fenomeno_2026`<br>`Lamborghini_FenomenoRReward_2027` |
| 40 | Lamborghini Sián FKP 37 / Lamborghini Sián FKP 37 Ad Personam | T5 | 2 | `Lamborghini_FewOffAdPersonam_2020`<br>`Lamborghini_FewOff_2020` |
| 41 | Lamborghini Huracán Sterrato / Lamborghini Huracán Sterrato 'Avventure Ivernale’ | T5 | 2 | `Lamborghini_HuracanSterratoHoliday_2021`<br>`Lamborghini_HuracanSterratoReward_2021` |
| 42 | LB Lamborghini Aventador Coupé | T5 | 2 | `Lamborghini_LBAventadorLP7004RewardVIP_2011`<br>`Lamborghini_LBAventadorLP7004Reward_2011` |
| 43 | Lamborghini Revuelto | T5 | 3 | `Lamborghini_RevueltoReward_2024`<br>`Lamborghini_RevueltoSS1_2024`<br>`Lamborghini_RevueltoSS2_2024` |
| 44 | Lexus LFA / Lexus LFA Nürburgring Package | T5 | 2 | `Lexus_LFANurburgringPackage_2011`<br>`Lexus_LFA_2011` |
| 45 | Maserati MC12 Stradale / Maserati MC12 Stradale 'Carbon Blu' | T5 | 2 | `Maserati_MC12CarbonBlue_2004`<br>`Maserati_MC12_2004` |
| 46 | Maserati MC20 / Maserati MC20 Cielo | T5 | 2 | `Maserati_MC20CieloReward_2023`<br>`Maserati_MC20Coupe_2021` |
| 47 | Han's Veilside Fortune Mazda RX-7 / LB Silhouette Mazda RX-7 / SpecialEffect LB Silhouette Mazda RX-7 | T5 | 3 | `Mazda_LBSuperSilhouetteRX7SE_1993`<br>`Mazda_LBSuperSilhouetteRX7_1993`<br>`Mazda_RX7F3_1993` |
| 48 | Neela's Veilside 'VSD1-GT' Mazda RX-8 / Rocket Bunny Mazda RX-8 | T4 | 2 | `Mazda_RBRX8_2004`<br>`Mazda_RX8F3_2004` |
| 49 | McLaren 765LT / McLaren 765LT Spider | T5 | 2 | `McLaren_765LTSpiderRewardRecycled_2021`<br>`McLaren_765LT_2021` |
| 50 | 2020 McLaren Elva GOSH Edition / 2021 McLaren Elva | T5 | 2 | `McLaren_ElvaGOSH_2021`<br>`McLaren_ElvaWindscreenReward_2021` |
| 51 | 2020 McLaren Elva / 2020 McLaren Elva M1A by MSO | T5 | 2 | `McLaren_ElvaMSO_2021`<br>`McLaren_Elva_2021` |
| 52 | McLaren Senna / McLaren Senna "Launch Edition" / McLaren Senna GOSH Edition | T5 | 3 | `McLaren_SennaGOSH_2018`<br>`McLaren_SennaLE_2018`<br>`McLaren_Senna_2018` |
| 53 | McLaren Senna GTR / McLaren Senna GTR LM "Gulf Livery" | T5 | 2 | `McLaren_SennaGTRLM_2020`<br>`McLaren_SennaGTR_2020` |
| 54 | McLaren Speedtail | T5 | 2 | `McLaren_SpeedtailOrange_2019`<br>`McLaren_Speedtail_2019` |
| 55 | Mercedes-AMG F1 W11 EQ Performance #44 / Mercedes-AMG F1 W11 EQ Performance #77 | T5 | 2 | `MercedesAMGF1_W11VB_2020`<br>`MercedesAMGF1_W11_2020` |
| 56 | Sean's APR Mitsubishi Lancer Evolution IX / Voltex Mitsubishi Lancer Evolution IX | T4 | 2 | `Mitsubishi_LancerEvolutionIXF3_2006`<br>`Mitsubishi_VoltexEvoIXReward_2005` |
| 57 | Nilu27 NILU / Nilu27 NILU SUMAC RED · *new* | T5 | 2 | `Nilu27_NILU_2025`<br>`Nilu27_NILUSUMAC_2025` |
| 58 | Morimoto's Top Secret Nissan Fairlady Z (Z33) / Takashi's Veilside Nissan Fairlady Z (Z33) | T4 | 2 | `Nissan_350ZF3_2003`<br>`Nissan_TopSecret350ZF3_2003` |
| 59 | Rocket Bunny V2 Nissan Fairlady Z (Z33) | T4 | 2 | `Nissan_350ZRocketBunnyV2_2003`<br>`Nissan_350ZRocketBunny_2003` |
| 60 | Nissan GT-R50 Prototype by Italdesign / Nissan GT-R50 by Italdesign | T5 | 2 | `Nissan_GTR50Reward_2020`<br>`Nissan_GTR50_2021` |
| 61 | Pagani Utopia / Pagani Utopia 'Carbon Edition' / Pagani Utopia Roadster | T5 | 4 | `Pagani_C10Reward_2023`<br>`Pagani_C10_2023`<br>`Pagani_UtopiaRoadsterReward_2024`<br>`Pagani_UtopiaRoadster_2024` |
| 62 | Pagani Imola | T5 | 2 | `Pagani_ImolaGold_2021`<br>`Pagani_Imola_2021` |
| 63 | Pagani Zonda Arrivederci / Pagani Zonda Revo Barchetta / Pagani Zonda Revolución | T5 | 3 | `Pagani_ZondaArrivederci_2024`<br>`Pagani_ZondaREvoBarchetta_2021`<br>`Pagani_ZondaRevolucion_2013` |
| 64 | Pagani Zonda Cinque / Pagani Zonda Cinque Roadster | T5 | 3 | `Pagani_ZondaCinqueCoupe_2009`<br>`Pagani_ZondaCinqueRoadsterReward_2010`<br>`Pagani_ZondaCinqueRoadster_2010` |
| 65 | Automobili Pininfarina Battista Anniversario / Automobili Pininfarina Battista Edizione Nino Farina / Automobili-Pininfarina Battista | T5 | 3 | `Pininfarina_BattistaNinoFarina_2023`<br>`Pininfarina_BattistaReward_2022`<br>`Pininfarina_Battista_2020` |
| 66 | Porsche 911 GT2 RS Clubsport / Porsche 911 Flachbau RS (991.2) · *new* | T5 | 2 | `Porsche_911GT2RSClubSport_2019`<br>`Porsche_911FlachbauRS_2026` |
| 67 | Duke Dynamics Porsche 911 GT-RSR / Porsche 911 GT2 RS | T5 | 2 | `Porsche_911GT2RSGold_2017`<br>`Porsche_DD911GTRSRRewardRecycled_2017` |
| 68 | Duke Dynamics Porsche 911 GT-RSR / Porsche 911 GT2 RS "Weissach Package" | T5 | 3 | `Porsche_911GT2RSVIP_2017`<br>`Porsche_911GT2RS_2017`<br>`Porsche_DD911GTRSRReward_2017` |
| 69 | Porsche 911 GT3 Weissach Package (992.2) / Porsche 911 GT3 S/C (992.2) · *new* | T5 | 2 | `Porsche_911GT39922_2025`<br>`Porsche_911GT3SCReward_2027` |
| 70 | Porsche 935 'Salzburg' / Porsche 935 MARTINI RACING | T5 | 2 | `Porsche_935Salzburg_2019`<br>`Porsche_935_2019` |
| 71 | Hoonigan RWB Porsche 911 Turbo / RWB Porsche 911 (964) | T5 | 2 | `Porsche_RWB911Turbo_1991`<br>`Porsche_RWB964Reward_1991` |
| 72 | Radford Type 62-2 / Radford Type 62-2 GOSH Edition | T5 | 2 | `Radford_Type62GOSH_2021`<br>`Radford_Type62Reward_2021` |
| 73 | Rimac Nevera / Rimac Nevera Time Attack | T5 | 2 | `Rimac_NeveraReward_2022`<br>`Rimac_Nevera_2021` |
| 74 | SSC Tuatara 'Concept' | T5 | 2 | `SSC_TuataraGold_2019`<br>`SSC_Tuatara_2019` |
| 75 | SUBARU BRZ Rocket Bunny | T3 | 2 | `Subaru_BRZRocketBunnyVIP_2013`<br>`Subaru_BRZRocketBunny_2013` |
| 76 | Zenvo Aurora Tur | T5 | 2 | `Zenvo_AuroraTurReward_2024`<br>`Zenvo_AuroraTur_2024` |
| 77 | Zenvo TSR-GT / Zenvo TSR-S "Chassis No.2" | T5 | 2 | `Zenvo_TSRGTReward_2023`<br>`Zenvo_TSRS_2020` |
