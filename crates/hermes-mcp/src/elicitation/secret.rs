/// Words that mark a field as a secret, matched against each word of a
/// field's name, title and description and against each pair of adjacent words.
const SECRET_WORDS: &[&str] = &[
    "password",
    "passwd",
    "passphrase",
    "passcode",
    "secret",
    "token",
    "apikey",
    "accesskey",
    "privatekey",
    "secretkey",
    "credential",
    "credentials",
    "otp",
    "cvv",
    "cvc",
    "cardnumber",
    "pin",
    "onetime",
    "totp",
    "mfa",
    "2fa",
    "seedphrase",
    "recoverycode",
];

/// Whether `text` names a secret, such as `password`, `apiKey` or
/// `x-auth-token`.
pub(super) fn looks_secret(text: &str) -> bool {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut previous_lower = false;
    for c in text.chars() {
        if !c.is_alphanumeric() || (c.is_uppercase() && previous_lower) {
            words.push(std::mem::take(&mut word));
        }
        if c.is_alphanumeric() {
            word.extend(c.to_lowercase());
        }
        previous_lower = c.is_lowercase() || c.is_numeric();
    }
    words.push(word);
    words.retain(|word| !word.is_empty());
    let pairs = words.windows(2).map(|pair| pair.concat());
    words
        .iter()
        .cloned()
        .chain(pairs)
        .any(|word| SECRET_WORDS.contains(&word.as_str()))
}
