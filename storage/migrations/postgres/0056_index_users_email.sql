-- A password-reset request may name a user by address.
CREATE INDEX users_email ON users (email);
