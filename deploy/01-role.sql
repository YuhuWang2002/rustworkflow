\getenv app_password RUSTFLOW_DB_PASSWORD
CREATE ROLE rustflow WITH LOGIN PASSWORD :'app_password';
ALTER DATABASE rustflow OWNER TO rustflow;
REVOKE ALL ON DATABASE rustflow FROM PUBLIC;
