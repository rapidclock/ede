// Plain TSV fields can contain quotes. On a tie the shared grammar prefers quoted fields.
module.exports = require("../grammar")("tsv", "\t", /[^\t\r\n]+/);
