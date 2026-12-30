#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Touches {
    pub bouton_a: Vec<String>,
    pub bouton_b: Vec<String>,
    pub bouton_c: Vec<String>,
    pub molette: Vec<String>,
    pub tourner_droite: Vec<String>,
    pub tourner_gauche: Vec<String>,
}

impl Default for Touches {
    fn default() -> Self {
        Self {
            bouton_a: ["A", "Q", "ArrowLeft"].map(str::to_string).to_vec(),
            bouton_b: ["B", "Space", "Num2"].map(str::to_string).to_vec(),
            bouton_c: ["C", "D", "ArrowRight"].map(str::to_string).to_vec(),
            molette: ["Enter", "S", "Num0"].map(str::to_string).to_vec(),
            tourner_droite: vec!["ArrowUp".to_string()],
            tourner_gauche: vec!["ArrowDown".to_string()],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Bouton {
    Aucun,
    A,
    B,
    C,
    Molette,
}

impl Default for Bouton {
    fn default() -> Self {
        Self::Aucun
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Souris {
    pub primaire: Bouton,
    pub secondaire: Bouton,
    pub milieu: Bouton,
}

impl Default for Souris {
    fn default() -> Self {
        Self {
            primaire: Bouton::A,
            secondaire: Bouton::C,
            milieu: Bouton::Molette,
        }
    }
}
