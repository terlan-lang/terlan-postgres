// Read the public ABI so the generator and host agree on the image format.
#include "terlan.h"

#include <filesystem>
#include <fstream>
#include <iostream>
#include <memory>
#include <set>
#include <stdexcept>
#include <string>
#include <vector>

static const char *sql_type(terlan_kind_t kind) {
    switch (kind) {
        case TERLAN_INT: return "bigint";
        case TERLAN_FLOAT: return "double precision";
        case TERLAN_BOOL: return "boolean";
        case TERLAN_STRING: return "text";
        case TERLAN_BYTES: return "bytea";
        default: throw std::runtime_error("Unsupported SQL type");
    }
}

static std::string identifier(const std::string &name) {
    if (name.empty() || name.size() > 63 || (name.front() >= '0' && name.front() <= '9')
        || name.find_first_not_of("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789") != std::string::npos)
        throw std::runtime_error("Expected a PostgreSQL identifier of at most 63 bytes: " + name);
    return "\"" + name + "\"";
}

static std::string sql_literal(const std::string &s) {
    std::string text = "E'";
    for (char c : s) {
        if (c == '\'' || c == '\\') text += c;
        text += c;
    }
    return text + "'";
}

int main(int argc, char **argv) try {
    if (argc < 6) throw std::runtime_error("Expected WORKER STD_DIR IMAGE SCHEMA MODULE_PATH");
    std::set<std::string> triggers;
    for (int i = 6; i < argc; i += 2) {
        if (std::string(argv[i]) != "--trigger" || i + 1 == argc)
            throw std::runtime_error("Expected --trigger MODULE.FUNCTION");
        if (!triggers.insert(argv[i + 1]).second)
            throw std::runtime_error("Duplicate trigger export: " + std::string(argv[i + 1]));
    }
    if (terlan_abi_version() != TERLAN_ABI_VERSION) throw std::runtime_error("Incompatible Terlan ABI");
    const auto schema = identifier(argv[4]);
    const auto path = sql_literal(argv[5]);
    const auto size = std::filesystem::file_size(argv[3]);
    if (!size || size > (64u << 20)) throw std::runtime_error("Expected a library of up to 64 MiB");
    std::vector<char> image(size);
    if (!std::ifstream(argv[3], std::ios::binary).read(image.data(), size))
        throw std::runtime_error("Cannot read Terlan library");
    std::unique_ptr<terlan_vm_t, decltype(&terlan_vm_destroy)> vm(
        terlan_vm_create(argv[1], argv[2]), terlan_vm_destroy);
    if (!vm) throw std::runtime_error("Cannot configure the Terlan evaluator");
    terlan_library_t *raw = nullptr;
    std::unique_ptr<terlan_result_t, decltype(&terlan_result_free)> result(
        terlan_load_library(vm.get(), image.data(), image.size(), &raw), terlan_result_free);
    std::unique_ptr<terlan_library_t, decltype(&terlan_library_destroy)> lib(raw, terlan_library_destroy);
    if (!lib) throw std::runtime_error(result ? terlan_result_text(result.get()) : "Cannot load library");

    std::ofstream source, sql;
    source.exceptions(std::ios::failbit | std::ios::badbit);
    sql.exceptions(std::ios::failbit | std::ios::badbit);
    source.open("exports.inc");
    sql.open("install.sql");
    std::set<std::string> signatures;
    for (size_t i = 0; i < terlan_library_count(lib.get()); ++i) {
        auto fn = terlan_library_export(lib.get(), i);
        const std::string name = terlan_export_name(fn);
        const auto local = identifier(name.substr(name.rfind('.') + 1));
        const auto symbol = "terlan_sql_" + std::to_string(i);
        const auto arity = terlan_export_arity(fn);
        const bool trigger = triggers.erase(name) != 0;
        std::string signature = schema + "." + local + "(";
        for (size_t j = 0; !trigger && j < arity; ++j) {
            if (j) signature += ", ";
            signature += sql_type(terlan_export_parameter(fn, j));
        }
        signature += ")";
        if (!signatures.insert(signature).second)
            throw std::runtime_error("Duplicate SQL signature: " + signature);
        source << (trigger ? "TERLAN_TRIGGER(" : "TERLAN_FUNCTION(")
               << symbol << ", \"" << name << "\", " << arity << ")\n";
        sql << "-- " << name << "\nCREATE FUNCTION " << signature << " RETURNS "
            << (trigger ? "trigger" : sql_type(terlan_export_return(fn))) << "\n    AS " << path << ", '" << symbol
            << "' LANGUAGE C STRICT VOLATILE PARALLEL UNSAFE;\n";
    }
    if (!triggers.empty())
        throw std::runtime_error("Unknown trigger export: " + *triggers.begin());
    source.close();
    sql.close();
    return 0;
} catch (const std::exception &error) {
    std::cerr << "terlan-pg: " << error.what() << '\n';
    return 1;
}
